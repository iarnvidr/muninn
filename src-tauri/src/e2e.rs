//! Test automation hook, active only when `MUNINN_E2E_DIR` is set in the
//! environment of the launching process (never in a normal launch).
//!
//! A test drops `<id>.cmd.json` into that directory; the app executes it and
//! writes `<id>.res.json`. Used by the Linux/xvfb end-to-end checks to drive the
//! real window (open tabs, navigate, hibernate, read page values) while a script
//! takes screenshots.

use crate::shell::{label, Shell};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::Manager;

fn dir() -> Option<PathBuf> {
    // Native UI automation is restricted to explicit smoke launch and debug builds.
    if !cfg!(debug_assertions)
        || std::env::var_os("MUNINN_NATIVE_UI_SMOKE").is_none()
        || !std::env::args().any(|a| a == "--native-ui-smoke")
    {
        return None;
    }
    std::env::var_os("MUNINN_E2E_DIR").map(PathBuf::from)
}

pub fn store_result(id: &str, value: String) -> Result<(), String> {
    let d = dir().ok_or("automation is off")?;
    store_result_in(&d, id, &value)
}

fn store_result_in(d: &Path, id: &str, value: &str) -> Result<(), String> {
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("bad id".into());
    }
    publish_result(d, id, |file| file.write_all(value.as_bytes())).map_err(|e| e.to_string())
}

fn publish_result(
    d: &Path,
    id: &str,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let path = d.join(format!("{id}.res.json"));
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // Each publisher owns its staging file, even when replying to the same ID.
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    write(tmp.as_file_mut())?;
    // Only the rename exposes the complete response to the reader. The temporary
    // file's drop handles cleanup if the write or rename fails.
    tmp.persist(path).map(|_| ()).map_err(|e| e.error)
}

fn respond(d: &Path, id: &str, v: &Value) {
    let _ = publish_result(d, id, |file| file.write_all(v.to_string().as_bytes()));
}

pub fn start(shell: &Arc<Shell>) {
    let Some(d) = dir() else { return };
    let _ = std::fs::create_dir_all(&d);
    let shell = shell.clone();
    std::thread::Builder::new()
        .name("muninn-e2e".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(200));
            let Ok(read) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut cmds: Vec<PathBuf> = read
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().ends_with(".cmd.json"))
                .collect();
            cmds.sort();
            for path in cmds {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let _ = std::fs::remove_file(&path);
                let Ok(cmd) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let id = cmd["id"].as_str().unwrap_or("x").to_string();
                run(&shell, &d, &id, &cmd);
            }
        })
        .ok();
}

fn run(shell: &Arc<Shell>, d: &std::path::Path, id: &str, cmd: &Value) {
    let u64_of = |k: &str| cmd["args"][k].as_u64().unwrap_or(0);
    let str_of = |k: &str| cmd["args"][k].as_str().unwrap_or("").to_string();
    match cmd["op"].as_str().unwrap_or("") {
        #[cfg(all(debug_assertions, target_os = "macos"))]
        "settings_menu" | "search_menu" | "address_menu" => {
            let search = cmd["op"] == "search_menu";
            let address = cmd["op"] == "address_menu";
            let tab = cmd["tab_id"].as_u64().unwrap_or(0);
            let app = shell.app.clone();
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let _ = shell.app.run_on_main_thread(move || {
                let result = (|| -> Result<Value, &'static str> {
                    let view = app
                        .get_webview(&label(tab))
                        .ok_or("native focus view missing")?;
                    view.set_focus().map_err(|_| "native focus failed")?;
                    // Inspect the actual Cocoa accelerator and invoke the real
                    // menu action with the YouTube webview holding focus.
                    use objc2::{class, msg_send, runtime::AnyObject};
                    unsafe {
                        let native: *mut AnyObject =
                            msg_send![class!(NSApplication), sharedApplication];
                        let menu: *mut AnyObject = msg_send![native, mainMenu];
                        let root_index = if search || address { 3isize } else { 0isize };
                        let root: *mut AnyObject = msg_send![menu, itemAtIndex: root_index];
                        let submenu: *mut AnyObject = msg_send![root, submenu];
                        let item_title = if address {
                            c"Search or Open Address…"
                        } else if search {
                            c"Search Muninn…"
                        } else {
                            c"Settings…"
                        };
                        let title: *mut AnyObject =
                            msg_send![class!(NSString), stringWithUTF8String: item_title.as_ptr()];
                        let item: *mut AnyObject = msg_send![submenu, itemWithTitle: title];
                        if item.is_null() {
                            return Err("Settings menu item missing");
                        }
                        let key: *mut AnyObject = msg_send![item, keyEquivalent];
                        let chars: *const std::ffi::c_char = msg_send![key, UTF8String];
                        if chars.is_null() {
                            return Err("Settings accelerator missing");
                        }
                        let comma = std::ffi::CStr::from_ptr(chars).to_bytes() == b",";
                        let expected = std::ffi::CStr::from_ptr(chars).to_bytes()
                            == if address {
                                b"l"
                            } else if search {
                                b"k"
                            } else {
                                b","
                            };
                        let modifiers: usize = msg_send![item, keyEquivalentModifierMask];
                        let command = modifiers & (1 << 20) != 0;
                        let index: isize = msg_send![submenu, indexOfItem: item];
                        let _: () = msg_send![submenu, performActionForItemAtIndex: index];
                        Ok(json!({"ok":expected && command,"comma":comma,"command":command}))
                    }
                })();
                let _ = sender.send(result);
            });
            let result = receiver.recv_timeout(Duration::from_secs(10));
            respond(
                d,
                id,
                &match result {
                    Ok(Ok(value)) => value,
                    _ => json!({"ok":false,"error":"Settings menu fixture failed"}),
                },
            );
        }
        "youtube_cookie_fixture" => {
            // The real persistent YouTube WKWebView store, with synthetic
            // credentials only. Read on this worker, never the UI thread.
            let tab = shell.new_tab(Some("https://www.youtube.com/"));
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let webview = loop {
                if let Some(view) = shell.app.get_webview(&label(tab)) {
                    break Some(view);
                }
                if std::time::Instant::now() > deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let result = (|| -> Result<Value, &'static str> {
                let view = webview.as_ref().ok_or("fixture webview missing")?;
                let cookie =
                    tauri::webview::Cookie::build(("MUNINN_NATIVE_SESSION_TEST", "synthetic-only"))
                        .domain(".youtube.com")
                        .path("/")
                        .secure(true)
                        .http_only(true)
                        .build();
                view.set_cookie(cookie.clone())
                    .map_err(|_| "fixture cookie setup failed")?;
                shell.core.invalidate_youtube_account();
                let reader = shell
                    .core
                    .youtube_cookie_reader
                    .read()
                    .unwrap()
                    .clone()
                    .ok_or("native cookie reader missing")?;
                // No page_state, account ID or observed sign-in is supplied.
                let cookies = reader().map_err(|_| "native reader failed")?;
                let initial = cookies.iter().any(|cookie| {
                    cookie.name == "MUNINN_NATIVE_SESSION_TEST"
                        && cookie.value == "synthetic-only"
                        && cookie.secure
                        && cookie.http_only
                        && cookie.path == "/"
                        && cookie.domain == ".youtube.com"
                });
                let mut rotated = cookie.clone();
                rotated.set_value("synthetic-rotated");
                view.set_cookie(rotated)
                    .map_err(|_| "fixture rotation failed")?;
                let rotated = reader()
                    .map_err(|_| "native reread failed")?
                    .iter()
                    .any(|cookie| {
                        cookie.name == "MUNINN_NATIVE_SESSION_TEST"
                            && cookie.value == "synthetic-rotated"
                    });
                let _ = view.delete_cookie(cookie);
                let cleared = !reader()
                    .map_err(|_| "native sign-out reread failed")?
                    .iter()
                    .any(|cookie| cookie.name == "MUNINN_NATIVE_SESSION_TEST");
                Ok(
                    json!({"ok":initial && rotated && cleared,"before_observation":initial,"after_rotation":rotated,"after_deletion":cleared}),
                )
            })();
            shell.close_tab(tab);
            respond(
                d,
                id,
                &match result {
                    Ok(result) => result,
                    Err(error) => json!({"ok":false,"error":error}),
                },
            );
        }
        "state" => {
            let mut state = shell.tabs_state();
            state["process_id"] = json!(std::process::id());
            state["executable_path"] = std::env::current_exe()
                .ok()
                .map(|path| json!(path.to_string_lossy().into_owned()))
                .unwrap_or(Value::Null);
            state["window_visible"] = json!(shell
                .app
                .get_window(crate::shell::MAIN)
                .is_some_and(|w| w.is_visible().unwrap_or(false)));
            respond(d, id, &state);
        }
        "call" => {
            match cmd["name"].as_str().unwrap_or("") {
                "tab_new" => {
                    let url = cmd["args"]["url"].as_str().map(str::to_string);
                    let n = shell.new_tab(url.as_deref());
                    return respond(d, id, &json!({"ok": true, "id": n}));
                }
                "tab_go" => shell.go(u64_of("id"), &str_of("input")),
                "tab_activate" => shell.activate(u64_of("id")),
                "tab_close" => shell.close_tab(u64_of("id")),
                "tab_hibernate" => shell.hibernate(u64_of("id")),
                "tab_back" => shell.back(u64_of("id")),
                "tab_forward" => shell.forward(u64_of("id")),
                "tab_open_video" => shell.open_video(u64_of("id"), &str_of("video_id"), false),
                "app_open_link" => crate::open_app_links(&shell.app, [str_of("url")]),
                "window_hide" => {
                    if let Some(window) = shell.app.get_window(crate::shell::MAIN) {
                        let _ = window.hide();
                    }
                }
                "hibernate_pass" => {
                    return respond(d, id, &json!({"ok": true, "slept": shell.hibernate_pass()}))
                }
                other => {
                    return respond(
                        d,
                        id,
                        &json!({"ok": false, "error": format!("unknown call {other}")}),
                    )
                }
            }
            respond(d, id, &json!({"ok": true}));
        }
        "eval" => {
            let target = cmd["target"].as_str().unwrap_or("chrome");
            let wlabel = match target {
                "chrome" => crate::shell::CHROME.to_string(),
                "active" => match shell.tabs_state()["active"].as_u64() {
                    Some(a) => label(a),
                    None => return respond(d, id, &json!({"ok": false, "error": "no active tab"})),
                },
                t => label(
                    t.strip_prefix("tab:")
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(0),
                ),
            };
            let Some(wv) = shell.app.get_webview(&wlabel) else {
                return respond(
                    d,
                    id,
                    &json!({"ok": false, "error": format!("no web view {wlabel}")}),
                );
            };
            let js = cmd["js"].as_str().unwrap_or("null");
            let wrapped = format!(
                "(async()=>{{let r;try{{r=await (async()=>{{{js}\n}})()}}catch(e){{r={{error:String(e)}}}}\
                 try{{await window.__TAURI_INTERNALS__.invoke('e2e_result',{{id:'{id}',value:JSON.stringify(r===undefined?null:r)}})}}catch(e){{}}}})()"
            );
            if let Err(e) = wv.eval(wrapped) {
                respond(d, id, &json!({"ok": false, "error": e.to_string()}));
            }
        }
        // Synchronous eval whose value comes back through the runtime itself, so it also works on
        // pages without IPC access (Google sign-in).
        "evalsync" => {
            let target = cmd["target"].as_str().unwrap_or("active");
            let wlabel = match target {
                "chrome" => crate::shell::CHROME.to_string(),
                "active" => match shell.tabs_state()["active"].as_u64() {
                    Some(a) => label(a),
                    None => return respond(d, id, &json!({"ok": false, "error": "no active tab"})),
                },
                t => label(
                    t.strip_prefix("tab:")
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(0),
                ),
            };
            let Some(wv) = shell.app.get_webview(&wlabel) else {
                return respond(
                    d,
                    id,
                    &json!({"ok": false, "error": format!("no web view {wlabel}")}),
                );
            };
            let js = cmd["js"].as_str().unwrap_or("null");
            let (dir, rid) = (d.to_path_buf(), id.to_string());
            let r = wv.eval_with_callback(format!("(function(){{{js}\n}})()"), move |value| {
                let parsed: Value = serde_json::from_str(&value).unwrap_or(Value::String(value));
                respond(&dir, &rid, &parsed);
            });
            if let Err(e) = r {
                respond(d, id, &json!({"ok": false, "error": e.to_string()}));
            }
        }
        other => respond(
            d,
            id,
            &json!({"ok": false, "error": format!("unknown op {other}")}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Read;

    #[test]
    fn final_name_is_absent_until_the_response_is_complete() {
        let d = tempfile::tempdir().unwrap();
        let response = d.path().join("native0001.res.json");
        publish_result(d.path(), "native0001", |file| {
            file.write_all(b"{")?;
            assert!(!response.exists());
            assert_eq!(fs::read_dir(d.path())?.count(), 1);
            file.write_all(br#""ok":true}"#)
        })
        .unwrap();

        let raw = fs::read(&response).unwrap();
        fs::remove_file(response).unwrap();
        assert_eq!(raw, br#"{"ok":true}"#);
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn overlapping_publications_for_the_same_id_use_separate_files() {
        let d = tempfile::tempdir().unwrap();
        let response = d.path().join("eval.res.json");
        store_result_in(d.path(), "eval", "null").unwrap();
        publish_result(d.path(), "eval", |file| {
            file.write_all(b"[")?;
            let mut reader = fs::File::open(&response)?;
            store_result_in(d.path(), "eval", "true").unwrap();
            // A reader already holding the previous response still gets those bytes.
            let mut previous = String::new();
            reader.read_to_string(&mut previous)?;
            assert_eq!(previous, "null");
            assert_eq!(fs::read(&response)?, b"true");
            file.write_all(b"false]")
        })
        .unwrap();

        assert_eq!(fs::read(response).unwrap(), b"[false]");
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn write_failure_preserves_previous_response_and_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let response = d.path().join("eval.res.json");
        store_result_in(d.path(), "eval", "null").unwrap();
        let error = publish_result(d.path(), "eval", |file| {
            file.write_all(b"{")?;
            Err(io::Error::other("injected write failure"))
        })
        .unwrap_err();

        assert_eq!(error.to_string(), "injected write failure");
        assert_eq!(fs::read(response).unwrap(), b"null");
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn rename_failure_is_returned_and_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let response = d.path().join("blocked.res.json");
        fs::create_dir(&response).unwrap();
        assert!(store_result_in(d.path(), "blocked", "null").is_err());
        respond(d.path(), "blocked", &Value::Null); // Non-IPC replies are best-effort.
        assert!(response.is_dir());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn cookie_and_eval_replies_keep_their_serialized_bytes() {
        let d = tempfile::tempdir().unwrap();
        let cookie = json!({
            "ok": true, "before_observation": true, "after_rotation": true, "after_deletion": true
        });
        respond(d.path(), "native0001", &cookie);
        assert_eq!(
            fs::read_to_string(d.path().join("native0001.res.json")).unwrap(),
            cookie.to_string()
        );

        let eval = " { \"value\" : \"café\" }\n";
        store_result_in(d.path(), "native_0002-A", eval).unwrap();
        assert_eq!(
            fs::read(d.path().join("native_0002-A.res.json")).unwrap(),
            eval.as_bytes()
        );
        for bad in ["../escape", "native.0003", "λ"] {
            assert_eq!(store_result_in(d.path(), bad, eval).unwrap_err(), "bad id");
        }
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 2);
    }
}
