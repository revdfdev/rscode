use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use config::registry::Registry;
use config::service::Settings;
use gpui::{Entity, TestAppContext, VisualTestContext};
use serde_json::{Value, json};

use crate::host_sync::{HostMessage, HostSync};
use crate::languages::Languages;
use crate::theme::load_theme;
use crate::workbench::Workbench;
use crate::workbench::activity::Badge;
use crate::workbench::view_panes::PaneContainer;

/// A window whose extension contributes the Source Control webview view `test.web` while `test.show` holds, the messages
/// to its host, and its folder.
fn webview_view_window<'a>(cx: &'a mut TestAppContext, name: &str) -> (Entity<Workbench>, &'a mut VisualTestContext, Receiver<HostMessage>, PathBuf) {
    let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
    let themes = exthost::scan::scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
    let theme = load_theme(&[themes], "Dark Modern").unwrap();
    let dir = std::env::temp_dir().join(format!("rscode-webview-view-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let workspace = config::workspace::Workspace::folder(dir.clone());
    let settings = Arc::new(Mutex::new(Settings::load(Registry::with_extensions(&[]), dir.join("User"), Some(workspace.clone()))));
    let view = json!({ "type": "webview", "id": "test.web", "name": "Web", "when": "test.show" });
    let extension = exthost::scan::ScannedExtension { id: "test.views".into(), location: "/x".into(), description: json!({ "contributes": { "views": { "scm": [view] } } }).into() };
    let (sender, receiver) = std::sync::mpsc::channel();
    let (workbench, cx) = cx.add_window_view(|_, cx| {
        let mut workbench = Workbench::new(theme, app_root.clone(), Some(workspace), Languages::new(&[]), settings, HostSync::new(sender), cx);
        workbench.set_tree_views(std::slice::from_ref(&extension), cx);
        workbench.extensions = vec![extension];
        workbench
    });
    cx.update(|window, _| window.activate_window());
    draw(cx);
    (workbench, cx, receiver, dir)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| drop(window.draw(cx)));
    cx.run_until_parked();
}

fn register_provider(workbench: &Entity<Workbench>, cx: &mut VisualTestContext) {
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.handle_webview_views_request("$registerWebviewViewProvider", &[json!({ "id": "test.views" }), json!("test.web"), json!({})], window, cx)));
}

/// viewsExtensionPoint.ts registers a `type: webview` view in its own container under its `when`, like a tree view:
/// a Source Control webview view resolves only while its `when` holds and its pane shows, and badges Source Control.
#[gpui::test]
fn a_webview_view_shows_in_its_own_container_while_its_when_holds(cx: &mut TestAppContext) {
    let (workbench, cx, receiver, dir) = webview_view_window(cx, "when");
    let focus_view = |cx: &mut VisualTestContext| {
        drop(workbench.update_in(cx, |workbench, window, cx| workbench.execute_command("test.web.focus", Vec::new(), window, cx)));
        draw(cx);
        receiver.try_iter().filter(|message| message.method == "$resolveWebviewView").map(|message| message.args[1].clone()).collect::<Vec<Value>>()
    };
    register_provider(&workbench, cx);

    assert_eq!(focus_view(cx), Vec::<Value>::new(), "a webview view whose when is false is not shown");
    drop(workbench.update_in(cx, |workbench, window, cx| workbench.execute_command("_setContext", vec![json!("test.show"), json!(true)], window, cx)));
    draw(cx);
    assert_eq!(focus_view(cx), vec![json!("test.web")]);
    assert!(workbench.read_with(cx, |workbench, _| workbench.view_pane_expanded(PaneContainer::Scm, "test.web")));

    let badges = |badge: Value, container: &str, cx: &mut VisualTestContext| {
        workbench.update_in(cx, |workbench, window, cx| drop(workbench.handle_webview_views_request("$setWebviewViewBadge", &[json!("webview-view-1"), badge], window, cx)));
        workbench.read_with(cx, |workbench, _| workbench.container_badges(container))
    };
    assert!(badges(json!({ "value": 3, "tooltip": "3 items" }), "workbench.view.scm", cx).contains(&Badge::Number(3)));
    assert!(!badges(json!({ "value": 3 }), "workbench.view.explorer", cx).contains(&Badge::Number(3)));
    assert!(!badges(Value::Null, "workbench.view.scm", cx).contains(&Badge::Number(3)));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// mainThreadWebviewViews.ts disposes its `_webviewViews` with the host (webviewViewPane.ts clears the webview and
/// `_activated`): the next host resolves the view again, into a webview of its own that takes the host's calls.
#[gpui::test]
fn a_webview_view_resolves_again_after_a_host_restart(cx: &mut TestAppContext) {
    let (workbench, cx, receiver, dir) = webview_view_window(cx, "restart");
    register_provider(&workbench, cx);
    drop(workbench.update_in(cx, |workbench, window, cx| workbench.execute_command("_setContext", vec![json!("test.show"), json!(true)], window, cx)));
    draw(cx);
    drop(workbench.update_in(cx, |workbench, window, cx| workbench.execute_command("test.web.focus", Vec::new(), window, cx)));
    draw(cx);
    let resolved = || receiver.try_iter().filter(|message| message.method == "$resolveWebviewView").map(|message| message.args[0].clone()).collect::<Vec<Value>>();
    let set_html = |handle: &Value, html: &str, cx: &mut VisualTestContext| {
        workbench.update_in(cx, |workbench, window, cx| drop(workbench.handle_webview_request("$setHtml", &[handle.clone(), json!(html)], window, cx)));
    };
    let pages = |cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, _| workbench.webview_panels.panels.iter().map(|panel| (json!(panel.handle), panel.html.clone())).collect::<Vec<_>>());
    let first = resolved();
    assert_eq!(first.len(), 1);
    set_html(&first[0], "old", cx);

    workbench.update(cx, |workbench, cx| workbench.stop_extension_host(cx));
    assert_eq!(pages(cx), [], "the stopped host's webview goes with it");
    register_provider(&workbench, cx);
    draw(cx);
    let second = resolved();
    assert_eq!(second.len(), 1, "the new host resolves the view");
    assert_ne!(second, first, "a late call for the old webview does not reach the new one");
    set_html(&second[0], "new", cx);
    assert_eq!(pages(cx), [(second[0].clone(), "new".to_owned())]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// mainThreadWebviewViews.ts `webviewView.onDispose`: a view whose `when` turns false loses its pane, so the extension
/// hears it hide, then `$disposeWebviewView`, and the next show resolves a new webview. A hidden side bar only hides it.
#[gpui::test]
fn a_webview_view_is_disposed_when_its_when_turns_false(cx: &mut TestAppContext) {
    let (workbench, cx, receiver, dir) = webview_view_window(cx, "dispose");
    register_provider(&workbench, cx);
    let run = |command: &str, args: Vec<Value>, cx: &mut VisualTestContext| {
        drop(workbench.update_in(cx, |workbench, window, cx| workbench.execute_command(command, args, window, cx)));
        draw(cx);
    };
    let messages = || {
        let methods = ["$resolveWebviewView", "$onDidChangeWebviewViewVisibility", "$disposeWebviewView"];
        receiver.try_iter().filter(|message| methods.contains(&message.method)).map(|message| (message.method, message.args[0].clone(), message.args.get(1).cloned().unwrap_or(Value::Null))).collect::<Vec<_>>()
    };
    let first = json!("webview-view-1");
    run("_setContext", vec![json!("test.show"), json!(true)], cx);
    run("test.web.focus", Vec::new(), cx);
    assert_eq!(messages(), [("$resolveWebviewView", first.clone(), json!("test.web"))]);
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.handle_webview_views_request("$setWebviewViewTitle", &[first.clone(), json!("Old title")], window, cx));
        drop(workbench.handle_webview_views_request("$setWebviewViewBadge", &[first.clone(), json!({ "value": 3 })], window, cx));
    });

    run("workbench.action.toggleSidebarVisibility", Vec::new(), cx);
    run("workbench.action.toggleSidebarVisibility", Vec::new(), cx);
    let shown = |visible: bool| ("$onDidChangeWebviewViewVisibility", first.clone(), json!(visible));
    assert_eq!(messages(), [shown(false), shown(true)], "the pane stays, so the webview does too");

    run("_setContext", vec![json!("test.show"), json!(false)], cx);
    assert_eq!(messages(), [shown(false), ("$disposeWebviewView", first, Value::Null)]);
    assert_eq!(workbench.read_with(cx, |workbench, _| workbench.webview_panels.panels.len()), 0, "the webview goes with the pane");
    assert_eq!(workbench.read_with(cx, |workbench, _| workbench.webview_view_badge("test.web").cloned()), None, "the badge goes with the pane");

    run("_setContext", vec![json!("test.show"), json!(true)], cx);
    run("test.web.focus", Vec::new(), cx);
    assert_eq!(messages(), [("$resolveWebviewView", json!("webview-view-2"), json!("test.web"))]);
    let title = workbench.read_with(cx, |workbench, _| workbench.webview_views.panes["test.web"].title.clone());
    assert_eq!(title, None, "the new pane shows the contributed name");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// viewContainerModel.ts keeps a moved view's hidden state in the container it is in now: hiding the view there
/// removes its pane, which disposes the webview.
#[gpui::test]
fn a_moved_webview_view_is_disposed_when_hidden_in_its_new_container(cx: &mut TestAppContext) {
    let (workbench, cx, receiver, dir) = webview_view_window(cx, "moved");
    register_provider(&workbench, cx);
    let run = |command: &str, args: Vec<Value>, cx: &mut VisualTestContext| {
        drop(workbench.update_in(cx, |workbench, window, cx| workbench.execute_command(command, args, window, cx)));
        draw(cx);
    };
    run("_setContext", vec![json!("test.show"), json!(true)], cx);
    workbench.update(cx, |workbench, cx| workbench.move_view_to_container("test.web", "workbench.view.explorer", cx));
    run("test.web.focus", Vec::new(), cx);
    let resolved = receiver.try_iter().filter(|message| message.method == "$resolveWebviewView").count();
    assert_eq!(resolved, 1);

    let explorer = crate::workbench::view_locations::pane_container("workbench.view.explorer").key();
    workbench.update(cx, |workbench, cx| workbench.toggle_view_visibility(explorer, "test.web", cx));
    draw(cx);
    let disposed: Vec<Value> = receiver.try_iter().filter(|message| message.method == "$disposeWebviewView").map(|message| message.args[0].clone()).collect();
    assert_eq!(disposed, [json!("webview-view-1")]);
    std::fs::remove_dir_all(&dir).unwrap();
}
