use std::path::Path;

use exthost::scan::scan_extension;
use exthost::session::ForwardedRequest;
use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};

use crate::editor::{Position, Selection};
use crate::host_sync::HostSync;
use crate::languages::Languages;
use crate::theme::load_theme;
use crate::workbench::Workbench;

fn request(workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext, method: &str, args: Value) {
    let request = ForwardedRequest { req: 1, proxy: "MainThreadLanguageFeatures", method: method.into(), args: args.as_array().unwrap().clone() };
    drop(workbench.update_in(cx, |workbench, window, cx| workbench.handle_host_request(request, window, cx)));
}

/// typescript-language-features' JSDoc continuation as `languages.setLanguageConfiguration` sends it: an
/// `IOnEnterRuleDto` with `indentAction` `IndentAction.None` and the regexes as `{ pattern, flags }`.
fn jsdoc_configuration() -> Value {
    json!({
        "comments": { "lineComment": "//", "blockComment": ["/*", "*/"] },
        "wordPattern": { "pattern": "[a-z]+", "flags": "" },
        "onEnterRules": [{ "beforeText": { "pattern": "^\\s*/\\*\\*(?!/)([^\\*]|\\*(?!/))*$", "flags": "" }, "action": { "indentAction": 0, "appendText": " * " } }],
    })
}

/// mainThreadLanguageFeatures.ts `$setLanguageConfiguration`: the configuration applies to the language's open models
/// and the typing rules until the registration's `$unregister`.
#[gpui::test]
fn an_extension_language_configuration_applies_until_unregistered(cx: &mut TestAppContext) {
    let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
    let theme = load_theme(&[scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap()], "Dark Modern").unwrap();
    let dir = std::env::temp_dir().join(format!("rscode-language-configuration-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.txt");
    std::fs::write(&file, "/**").unwrap();
    let (sender, _receiver) = std::sync::mpsc::channel();
    let (workbench, cx) = cx.add_window_view(|window, cx| {
        let mut workbench = Workbench::new(theme, app_root.clone(), None, Languages::new(&[]), crate::default_settings(), HostSync::new(sender), cx);
        workbench.open_file(file, true, window, cx);
        workbench
    });
    let block_comment = |workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, _| workbench.editors.active().unwrap().document().block_comment.clone());
    let enter = |workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext| {
        workbench.update_in(cx, |workbench, window, cx| {
            workbench.editors.active_mut().unwrap().set_selections(vec![Selection::caret(Position::new(0, 3))]);
            workbench.execute_command("type", vec![json!({ "text": "\n" })], window, cx);
            let lines = workbench.editors.active().unwrap().document().lines.clone();
            workbench.execute_command("undo", Vec::new(), window, cx);
            lines
        })
    };

    request(&workbench, cx, "$setLanguageConfiguration", json!([7, "no-such-language", jsdoc_configuration()]));
    assert_eq!(block_comment(&workbench, cx), None, "an unregistered language takes no configuration");

    request(&workbench, cx, "$setLanguageConfiguration", json!([7, "plaintext", jsdoc_configuration()]));
    assert_eq!(block_comment(&workbench, cx), Some(("/*".into(), "*/".into())));
    assert!(workbench.read_with(cx, |workbench, _| workbench.editors.active().unwrap().document().word_pattern.is_some()));
    assert_eq!(workbench.read_with(cx, |workbench, _| workbench.languages.comments("plaintext").line.map(str::to_owned)), Some("//".into()));
    assert_eq!(enter(&workbench, cx), ["/**", " * "]);

    request(&workbench, cx, "$unregister", json!([7]));
    assert_eq!(block_comment(&workbench, cx), None);
    assert!(workbench.read_with(cx, |workbench, _| workbench.editors.active().unwrap().document().word_pattern.is_none()));
    assert_eq!(enter(&workbench, cx), ["/**", ""]);
    let _ = std::fs::remove_dir_all(dir);
}

/// rpcProtocol.ts `_doInvokeHandler`: a method the actor does not have is an error, not `undefined`.
#[gpui::test]
fn an_unknown_method_of_a_routed_proxy_answers_an_error(cx: &mut TestAppContext) {
    let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
    let theme = load_theme(&[scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap()], "Dark Modern").unwrap();
    let (sender, _receiver) = std::sync::mpsc::channel();
    let (workbench, cx) = cx.add_window_view(|_, cx| Workbench::new(theme, app_root, None, Languages::new(&[]), crate::default_settings(), HostSync::new(sender), cx));
    let answer = workbench.update_in(cx, |workbench, window, cx| workbench.answer_host_request("MainThreadStatusBar", "$bar", &[], window, cx));
    assert_eq!(answer, Err(exthost::main_thread::serialized_error("Unknown method $bar on actor MainThreadStatusBar")));
}

/// mainThreadStorage.ts: an extension's `globalState` written in one window reaches the other windows of the profile.
/// Each takes it into its cache and its host gets `$acceptValue`, so the next `update` there keeps the new key.
#[gpui::test]
fn global_state_written_in_one_window_reaches_the_other_windows(cx: &mut TestAppContext) {
    use std::sync::mpsc::Receiver;
    use std::sync::{Arc, Mutex};

    use crate::host_sync::HostMessage;

    let dir = std::env::temp_dir().join(format!("rscode-global-state-windows-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("state.vscdb");
    let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
    let window = |cx: &mut TestAppContext| {
        let theme = load_theme(&[scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap()], "Dark Modern").unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let storage = Arc::new(Mutex::new(storage::Storage::open(&file)));
        let app_root = app_root.clone();
        let handle = cx.add_window(move |_, cx| {
            let mut workbench = Workbench::new(theme, app_root, None, Languages::new(&[]), crate::default_settings(), HostSync::new(sender), cx);
            workbench.restore_profile_state(storage.clone(), storage);
            workbench
        });
        (handle, receiver)
    };
    let ((first, first_host), (second, second_host)) = (window(cx), window(cx));
    cx.run_until_parked();
    let accepted = |host: &Receiver<HostMessage>| host.try_iter().filter(|message| message.method == "$acceptValue").map(|message| message.args).collect::<Vec<_>>();
    let set_value = |shared: bool, state: &Value, cx: &mut TestAppContext| {
        first
            .update(cx, |workbench, window, cx| {
                // The session thread writes the value and the workbench gets a copy of the call.
                if shared {
                    workbench.profile_storage.lock().unwrap().set("pub.ext", state.to_string());
                }
                let request = ForwardedRequest { req: 1, proxy: "MainThreadStorage", method: "$setValue".into(), args: vec![json!(shared), json!("pub.ext"), state.clone()] };
                drop(workbench.handle_host_request(request, window, cx));
            })
            .unwrap();
        cx.run_until_parked();
    };

    let state = json!({ "x": 1 });
    set_value(true, &state, cx);
    assert_eq!(accepted(&second_host), [vec![json!(true), json!("pub.ext"), json!(state.to_string())]]);
    let cached = second.update(cx, |workbench, _, _| workbench.profile_storage.lock().unwrap().get("pub.ext").map(str::to_owned)).unwrap();
    assert_eq!(cached, Some(state.to_string()), "the other window's cache has it too");
    assert_eq!(accepted(&first_host), Vec::<Vec<Value>>::new(), "the window that wrote it already has it");

    set_value(false, &json!({ "y": 2 }), cx);
    assert_eq!(accepted(&second_host), Vec::<Vec<Value>>::new(), "workspaceState stays in its window");
    // The windows still hold state.vscdb open, which Windows refuses to delete.
    let _ = std::fs::remove_dir_all(dir);
}
