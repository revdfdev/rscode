//! The views' clipboard when GTK runs on Wayland: GPUI's clipboard, carried into GTK's before a paste and out of it
//! after the page copies.
//!
//! GTK's Wayland connection is not GPUI's, and none of its surfaces ever has the keyboard (the views are offscreen
//! windows). A compositor offers the selection only to the client with the keyboard focus (`wl_data_device.selection`,
//! Weston's `weston_seat_send_selection`), so GTK never sees what another program copied: WebKit's Paste pasted
//! nothing. And it takes `wl_data_device.set_selection` only with the serial of a recent input event of that client,
//! which GTK's connection never receives (Weston's `weston_seat_set_selection` drops a serial older than the current
//! selection's): WebKit's Copy reached GTK's own clipboard and no other program. GTK keeps that clipboard in the process
//! all the same, and serves WebKit's Paste from it, so the views keep GTK's CLIPBOARD filled with GPUI's (`Mirror`),
//! which has the keyboard, right before each paste (`paste`), and hand GPUI what WebKit copies there (`Holder`).
//! Other compositors (Hyprland) do take GTK's `set_selection`, whatever its serial: whatever GTK's CLIPBOARD is given
//! replaces the desktop's selection there, so it is never given contents without targets, which would empty the
//! clipboard of every program (rscode#1528).
//! On X11 GTK's connection reads and owns the X selection as any client does, and none of this runs (`bridged`).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gpui::{App, ClipboardEntry, ClipboardItem, Image, ImageFormat};
use gtk::gdk;
use gtk::prelude::*;

use super::{Offscreen, pump};

thread_local! {
    /// What the next `sync` does: the views to paste into, and the text WebKit copied, once read.
    static PENDING: RefCell<Pending> = RefCell::new(Pending::default());
    /// Set while `Mirror::set` replaces GTK's contents, whose previous `Mirror` GTK drops then: no copy of the page's.
    static REPLACING: Cell<bool> = const { Cell::new(false) };
    /// `bridged`, once GTK has a display.
    static BRIDGED: Cell<Option<bool>> = const { Cell::new(None) };
    /// Whose contents GTK's CLIPBOARD had at the last `sync`.
    static HOLDER: Cell<Holder> = const { Cell::new(Holder::Nobody) };
}

#[derive(Default)]
struct Pending {
    pastes: Vec<Weak<Offscreen>>,
    /// What the page copied: its text, else its image.
    copied: Option<ClipboardItem>,
}

/// Whose contents GTK's CLIPBOARD has, of this process's: GDK forgets them when another program takes the selection
/// (`wl_data_source.cancelled`), and GTK never reads that program's.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Holder {
    /// None of the process's: nothing was copied here yet, or another program has the selection. Also the page's when
    /// they gave nothing to read, so that the next look reads them again: GTK does not tell when the page replaces its
    /// own contents.
    Nobody,
    Mirror,
    /// The page's, already read.
    Page,
}

impl Holder {
    /// The holder once GDK says whether the process owns the CLIPBOARD, and whether the page copied since the last look.
    /// A `Mirror` that was replaced or cancelled left `Nobody` (`Mirror`'s drop), so only the page can own it then.
    fn look(self, owned: bool) -> (Self, bool) {
        match (self, owned) {
            (_, false) => (Holder::Nobody, false),
            (Holder::Nobody, true) => (Holder::Page, true),
            (holder, true) => (holder, false),
        }
    }

    /// The holder after reading what the page copied, which gave a text or an image or not.
    fn read(gave: bool) -> Self {
        if gave { Holder::Page } else { Holder::Nobody }
    }
}

/// Whether GTK's clipboard is apart from GPUI's: GDK on Wayland (`gdk::Display`'s type), whatever GPUI runs on.
pub(super) fn bridged() -> bool {
    BRIDGED.with(|bridged| match bridged.get() {
        Some(bridged) => bridged,
        None => {
            let Some(display) = gdk::Display::default() else { return false };
            let wayland = is_wayland(display.type_().name());
            bridged.set(Some(wayland));
            wayland
        }
    })
}

fn is_wayland(display_type: &str) -> bool {
    display_type == "GdkWaylandDisplay"
}

/// Pastes GPUI's clipboard into `view` (`Offscreen::paste_from_gtk`) at the next `sync`, which has the `App`.
pub(super) fn paste(view: &Rc<Offscreen>) {
    PENDING.with(|pending| pending.borrow_mut().pastes.push(Rc::downgrade(view)));
    pump::nudge_pump();
}

fn gtk_clipboard() -> gtk::Clipboard {
    gtk::Clipboard::get(&gdk::Atom::intern("CLIPBOARD"))
}

/// Run by `pump_gtk` after GTK's events, with the `App`: hands GPUI what the page copied, and fills GTK's CLIPBOARD
/// with GPUI's before each pending paste. GTK sends no `owner-change` for its own process's change on Wayland, so each
/// run looks whether the page took the CLIPBOARD (`Holder::look`), which asks GDK's own record and no compositor.
pub(super) fn sync(cx: &mut App) {
    let (holder, page_copied) = HOLDER.get().look(gdk::selection_owner_get(&gdk::Atom::intern("CLIPBOARD")).is_some());
    HOLDER.set(holder);
    if page_copied {
        read_page_copy();
    }
    let (pastes, copied) = PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        (std::mem::take(&mut pending.pastes), pending.copied.take())
    });
    let mirrored = copied.is_some_and(|item| {
        // GPUI offers other programs no image.
        if item.text().is_some() {
            cx.write_to_clipboard(item.clone());
        }
        // In place of the page's contents, so that its next copy is seen and GPUI can read this one.
        Mirror::set(item, cx)
    });
    for view in pastes {
        let Some(view) = view.upgrade() else { continue };
        // GPUI still reads the offer from before a copy of this run. Without a text or an image to paste, GTK's CLIPBOARD
        // may still have an earlier paste's or another page's.
        if mirrored || cx.read_from_clipboard().is_some_and(|item| Mirror::set(item, cx)) {
            view.paste_from_gtk();
            pump::nudge_pump();
        }
    }
}

/// Reads what the page put in GTK's CLIPBOARD, its text, else its image, for `sync` to hand GPUI. The process's own
/// contents answer at once, inside each request.
fn read_page_copy() {
    fn copied(item: Option<ClipboardItem>) {
        HOLDER.set(Holder::read(item.is_some()));
        if item.is_some() {
            PENDING.with(|pending| pending.borrow_mut().copied = item);
            pump::nudge_pump();
        }
    }
    gtk_clipboard().request_text(|clipboard, text| match page_text(text) {
        Some(item) => copied(Some(item)),
        None => clipboard.request_contents(&gdk::Atom::intern("image/png"), |_, selection| {
            let png = selection.data();
            copied((!png.is_empty()).then(|| ClipboardItem { entries: vec![ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, png))] }));
        }),
    });
}

/// An empty text (`navigator.clipboard.writeText('')`) makes no `Mirror`: held as the page's, it would hide the next copy.
fn page_text(text: Option<&str>) -> Option<ClipboardItem> {
    text.filter(|text| !text.is_empty()).map(|text| ClipboardItem::new_string(text.to_owned()))
}

/// What GTK's CLIPBOARD offers of GPUI's: its text, else its image in the image's own format. GPUI reads a Wayland
/// selection's text before its image, so an offer of both is its text here. There is no offer of nothing (rscode#1528).
#[derive(Debug, PartialEq)]
enum Offer {
    Text(String),
    Image { mime: &'static str, bytes: Vec<u8> },
}

impl Offer {
    fn of(item: &ClipboardItem) -> Option<Self> {
        if let Some(text) = item.text() {
            return Some(Offer::Text(text));
        }
        item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(image) => Some(Offer::Image { mime: image.format.mime_type(), bytes: image.bytes.clone() }),
            _ => None,
        })
    }

    /// The targets GTK offers for it: GTK's text targets (`gtk_target_list_add_text_targets`) or the image's MIME type.
    fn targets(&self) -> Vec<&'static str> {
        match self {
            Offer::Text(_) => vec!["UTF8_STRING", "text/plain;charset=utf-8", "TEXT", "STRING", "COMPOUND_TEXT", "text/plain"],
            Offer::Image { mime, .. } => vec![mime],
        }
    }
}

/// GTK's CLIPBOARD contents as `sync` sets them. GTK drops them when anything else in the process sets the CLIPBOARD,
/// WebKit's Copy or a page's `execCommand('copy')` or `navigator.clipboard`, and when the compositor cancels them for
/// another program's: the next `sync` tells the two apart (`Holder::look`).
struct Mirror {
    offer: Offer,
}

impl Mirror {
    /// Gives GTK's CLIPBOARD the text or the image of `item`; false when it has neither or GTK refuses.
    fn set(item: ClipboardItem, cx: &App) -> bool {
        let Some(offer) = Offer::of(&item) else { return false };
        // Where the compositor takes GTK's selection, GPUI is offered it too and reads `item` for this target: asking
        // GTK would wait 4 s for this very thread to write it.
        let mark = cx.mirror_clipboard(item);
        let targets: Vec<gtk::TargetEntry> = offer.targets().into_iter().chain(mark.as_deref()).map(|target| gtk::TargetEntry::new(target, gtk::TargetFlags::empty(), 0)).collect();
        let mirror = Mirror { offer };
        REPLACING.set(true);
        let set = gtk_clipboard().set_with_data(&targets, move |_, selection, _| mirror.serve(selection));
        REPLACING.set(false);
        if set {
            HOLDER.set(Holder::Mirror);
        } else {
            eprintln!("[webview] GTK took no clipboard contents: the views' copies stay in GTK");
        }
        set
    }

    fn serve(&self, selection: &gtk::SelectionData) {
        match &self.offer {
            Offer::Text(text) => {
                selection.set_text(text);
            }
            Offer::Image { mime, bytes } => selection.set(&gdk::Atom::intern(mime), 8, bytes),
        }
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        if !REPLACING.get() {
            HOLDER.set(Holder::Nobody);
            pump::nudge_pump();
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{ClipboardEntry, ClipboardItem, Image, ImageFormat};

    use super::{Holder, Offer, is_wayland, page_text};

    #[test]
    fn only_gdks_wayland_display_has_a_clipboard_apart_from_gpuis() {
        assert!(is_wayland("GdkWaylandDisplay"));
        assert!(!is_wayland("GdkX11Display"));
    }

    #[test]
    fn gtk_offers_gpuis_text_else_its_image_in_its_own_format_else_nothing() {
        let text = ClipboardItem::new_string("a\nb".into());
        assert_eq!(Offer::of(&text), Some(Offer::Text("a\nb".into())));
        assert!(Offer::of(&text).unwrap().targets().contains(&"UTF8_STRING"));
        assert!(Offer::of(&text).unwrap().targets().contains(&"text/plain;charset=utf-8"));
        // WSLg's Weston offers a Windows image (CF_DIB) as image/bmp only.
        let image = ClipboardItem { entries: vec![ClipboardEntry::Image(Image::from_bytes(ImageFormat::Bmp, b"BM".to_vec()))] };
        assert_eq!(Offer::of(&image), Some(Offer::Image { mime: "image/bmp", bytes: b"BM".to_vec() }));
        assert_eq!(Offer::of(&image).unwrap().targets(), vec!["image/bmp"]);
        // Contents without targets would empty the desktop's clipboard (rscode#1528).
        assert_eq!(Offer::of(&ClipboardItem { entries: Vec::new() }), None);
    }

    #[test]
    fn another_programs_copy_is_no_copy_of_the_pages() {
        // Before any copy, and after another program's cancelled the views' or the page's contents.
        for holder in [Holder::Nobody, Holder::Mirror, Holder::Page] {
            assert_eq!(holder.look(false), (Holder::Nobody, false));
        }
    }

    #[test]
    fn a_pages_copy_is_seen_once_and_the_views_own_contents_never() {
        assert_eq!(Holder::Nobody.look(true), (Holder::Page, true));
        assert_eq!(Holder::Page.look(true), (Holder::Page, false));
        assert_eq!(Holder::Mirror.look(true), (Holder::Mirror, false));
    }

    #[test]
    fn a_text_copied_after_an_empty_one_is_seen() {
        let after_empty = Holder::read(page_text(Some("")).is_some());
        assert_eq!(after_empty.look(true), (Holder::Page, true));
        assert_eq!(page_text(Some("a")), Some(ClipboardItem::new_string("a".into())));
    }

    #[test]
    fn a_text_copied_after_contents_without_text_or_image_is_seen() {
        let (_, copied) = Holder::read(false).look(true);
        assert!(copied);
        assert_eq!(Holder::read(true).look(true), (Holder::Page, false));
    }
}
