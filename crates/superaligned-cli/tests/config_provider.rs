#![cfg(unix)]

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Child, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use superaligned_cli::platform::{command, set_mode};

type R<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const KEY: &str = "sk-very-secret-1";
const BUILD: &str = "0.2.20+0123456789.1798566907457";
const WORK: &str = "0b0e7a5c-3a43-4c1e-9f0e-1f6f0c1d2a11";
const LAB: &str = "7d1b8f7e-52a8-4b57-8d0c-5a3a2f3e4b22";

struct Rig(PathBuf);

impl Rig {
    fn new(build: &str) -> R<Self> {
        let root = std::env::temp_dir().join(format!("sa-provider-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("home"))?;
        let rig = Self(root);
        let bin = rig.app().join("superaligned-desktop");
        fs::create_dir_all(rig.app())?;
        fs::write(
            &bin,
            format!(
                "#!/bin/sh\n: '{build}'\nd=$(dirname \"$0\")\nprintf '%s\\n' \"$*\" >> \"$d/args\"\n[ -e \"$d/wait\" ] && exec sleep 60\nreq=$(cat)\nprintf '%s\\n' \"$req\" >> \"$d/reqs\"\nname=$(printf '%s' \"$req\" | sed -n 's/.*\"name\":\"\\([^\"]*\\)\".*/\\1/p')\nfor op in list save test use; do\ncase \"$req\" in *\"\\\"op\\\":\\\"$op\\\"\"*) sed \"s/@name/$name/\" \"$d/$op\" ;; esac\ndone\n"
            ),
        )?;
        set_mode(&bin, 0o755)?;
        rig.answer(
            "list",
            json!({"ok": {"providers": [provider(LAB, "Lab"), provider(WORK, "Work")], "default": WORK}}),
        )?;
        rig.answer("save", json!({"ok": provider(WORK, "Work")}))?;
        rig.answer("use", json!({"ok": {"default": LAB}}))?;
        rig.tested(true, true, "Works.")?;
        Ok(rig)
    }

    fn app(&self) -> PathBuf {
        self.0.join("app")
    }

    fn answer(&self, op: &str, val: Value) -> R {
        Ok(fs::write(self.app().join(op), format!("{val}\n"))?)
    }

    fn tested(&self, ok: bool, tools: bool, detail: &str) -> R {
        self.answer(
            "test",
            json!({"ok": {"ok": ok, "tools": tools, "detail": detail, "ms": 12}}),
        )
    }

    fn start(&self, args: &[&str], stdin: &str) -> R<Child> {
        let mut child = command(env!("CARGO_BIN_EXE_superaligned"))
            .args(["config", "provider"])
            .args(args)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("SUPERALIGNED_NO_UPDATE_CHECK", "1")
            .env("SUPERALIGNED_NO_PROMPT", "1")
            .env("WORK_KEY", KEY)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(stdin.as_bytes());
        }
        Ok(child)
    }

    fn run_in(&self, args: &[&str], stdin: &str) -> R<Output> {
        Ok(self.start(args, stdin)?.wait_with_output()?)
    }

    fn run(&self, args: &[&str]) -> R<Output> {
        let mut all = args.to_vec();
        all.extend(["--app", "app"]);
        self.run_in(&all, "")
    }

    fn requests(&self) -> R<Vec<Value>> {
        let path = self.app().join("reqs");
        if !path.exists() {
            return Ok(Vec::new());
        }
        let reqs = fs::read_to_string(&path)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()?;
        fs::remove_file(path)?;
        Ok(reqs)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn provider(id: &str, name: &str) -> Value {
    json!({
        "id": id, "name": name, "protocol": "responses", "url": "https://api.test/v1",
        "model": "gpt-1", "tools": false, "needsKey": true, "hasKey": true
    })
}

fn ops(reqs: &[Value]) -> Vec<&str> {
    reqs.iter().filter_map(|r| r["op"].as_str()).collect()
}

fn out(res: &Output) -> String {
    String::from_utf8_lossy(&res.stdout).into_owned()
}

fn err(res: &Output) -> String {
    String::from_utf8_lossy(&res.stderr).into_owned()
}

fn code(res: &Output) -> Option<i32> {
    res.status.code()
}

const ADD: [&str; 6] = [
    "add",
    "Work",
    "--base-url",
    "https://api.test/v1",
    "--model",
    "gpt-1",
];

#[test]
fn add_tests_first_and_saves_with_the_tools_that_were_found() -> R {
    let rig = Rig::new(BUILD)?;
    rig.tested(true, false, "No tool call.")?;
    for json in [false, true] {
        let mut args = ADD.to_vec();
        args.extend(["--key-stdin", "--app", "app"]);
        if json {
            args.push("--json");
        }
        let res = rig.run_in(&args, &format!("{KEY}\r\n"))?;
        assert_eq!(code(&res), Some(0), "{}", err(&res));
        assert!(!out(&res).contains(KEY) && !err(&res).contains(KEY));

        let input = |tools: bool| {
            json!({"name": "Work", "protocol": "chat-completions",
                "url": "https://api.test/v1", "model": "gpt-1", "tools": tools})
        };
        assert_eq!(
            rig.requests()?,
            [
                json!({"op": "test", "input": input(true), "key": KEY}),
                json!({"op": "save", "input": input(false), "key": KEY}),
            ]
        );
        if json {
            assert_eq!(
                serde_json::from_str::<Value>(&out(&res))?,
                json!({
                    "provider": provider(WORK, "Work"),
                    "test": {"ok": true, "tools": false, "detail": "No tool call.", "ms": 12}
                })
            );
        } else {
            assert!(out(&res).contains("tools do not work"), "{}", out(&res));
        }
    }
    let args = fs::read_to_string(rig.app().join("args"))?;
    assert_eq!(args, "provider\n".repeat(4));
    Ok(())
}

#[test]
fn a_failed_test_saves_nothing_unless_the_test_is_skipped() -> R {
    let rig = Rig::new(BUILD)?;
    rig.tested(false, false, "No\u{1b}[2J access.")?;
    let res = rig.run(&ADD)?;
    assert_eq!(code(&res), Some(1));
    assert!(out(&res).is_empty());
    assert!(err(&res).contains("No [2J access."), "{}", err(&res));
    assert!(err(&res).contains("--no-test"));
    assert_eq!(ops(&rig.requests()?), ["test"]);

    let res = rig.run(&[&ADD[..], &["--json"]].concat())?;
    assert_eq!(code(&res), Some(1));
    let shown: Value = serde_json::from_str(&out(&res))?;
    assert_eq!(shown["provider"], Value::Null);
    assert_eq!(shown["test"]["ok"], false);
    assert_eq!(ops(&rig.requests()?), ["test"]);

    let res = rig.run(&[&ADD[..], &["--no-test", "--json"]].concat())?;
    assert_eq!(code(&res), Some(0), "{}", err(&res));
    let shown: Value = serde_json::from_str(&out(&res))?;
    assert_eq!(shown["test"], Value::Null);
    let reqs = rig.requests()?;
    assert_eq!(ops(&reqs), ["save"]);
    assert_eq!(reqs[0]["input"]["tools"], true);
    assert_eq!(reqs[0].get("key"), None);
    Ok(())
}

#[test]
fn update_tests_only_when_the_connection_changes() -> R {
    let rig = Rig::new(BUILD)?;
    let update = |more: &[&str]| -> R<Vec<Value>> {
        let res = rig.run(&[&["update", "work"], more].concat())?;
        assert_eq!(code(&res), Some(0), "{more:?}: {}", err(&res));
        assert!(!out(&res).contains(KEY));
        let reqs = rig.requests()?;
        assert!(reqs[1..].iter().all(|r| r["id"] == WORK), "{more:?}");
        Ok(reqs)
    };

    let reqs = update(&["--name", " Office ", "--model", "gpt-1"])?;
    assert_eq!(ops(&reqs), ["list", "save"]);
    assert_eq!(
        reqs[1],
        json!({"op": "save", "id": WORK, "input": {"name": "Office", "protocol": "responses",
            "url": "https://api.test/v1", "model": "gpt-1", "tools": false}})
    );

    let reqs = update(&["--model", "gpt-2"])?;
    assert_eq!(ops(&reqs), ["list", "test", "save"]);
    assert_eq!(reqs[2]["input"]["tools"], true);
    assert!(reqs[1..].iter().all(|r| r.get("key").is_none()));

    for (opts, key) in [(&["--no-key"][..], ""), (&["--key-env", "WORK_KEY"], KEY)] {
        let reqs = update(opts)?;
        assert_eq!(ops(&reqs), ["list", "test", "save"], "{opts:?}");
        assert!(reqs[1..].iter().all(|r| r["key"] == key), "{opts:?}");
    }

    let reqs = update(&["--protocol", "messages", "--no-test"])?;
    assert_eq!(ops(&reqs), ["list", "save"]);
    assert_eq!(reqs[1]["input"]["tools"], false);

    let mut moved = provider(WORK, "Work");
    moved["hasKey"] = json!(false);
    moved["needsKey"] = json!(false);
    rig.answer("save", json!({"ok": moved}))?;
    let res = rig.run(&["update", "Work", "--base-url", "https://other.test"])?;
    assert_eq!(code(&res), Some(0), "{}", err(&res));
    assert!(out(&res).contains("address changed"), "{}", out(&res));
    Ok(())
}

#[test]
fn providers_are_found_by_id_and_by_name_in_any_case() -> R {
    let rig = Rig::new(BUILD)?;
    let res = rig.run(&["list", "--json"])?;
    assert_eq!(code(&res), Some(0), "{}", err(&res));
    assert_eq!(
        serde_json::from_str::<Value>(&out(&res))?,
        json!({"providers": [provider(LAB, "Lab"), provider(WORK, "Work")], "default": WORK})
    );
    let text = out(&rig.run(&["list"])?);
    assert!(
        text.contains("Work (default)") && text.contains("Lab\n"),
        "{text}"
    );
    rig.requests()?;

    for word in [LAB, "Lab", "lAB"] {
        let res = rig.run(&["show", word, "--json"])?;
        let mut want = provider(LAB, "Lab");
        want["default"] = json!(false);
        assert_eq!(serde_json::from_str::<Value>(&out(&res))?, want, "{word}");
        assert_eq!(ops(&rig.requests()?), ["list"]);

        let res = rig.run(&["test", word, "--model", "gpt-2", "--json"])?;
        assert_eq!(
            serde_json::from_str::<Value>(&out(&res))?,
            json!({"ok": true, "tools": true, "detail": "Works.", "ms": 12})
        );
        let reqs = rig.requests()?;
        assert_eq!(ops(&reqs), ["list", "test"]);
        assert_eq!(reqs[1]["id"], LAB);
        assert_eq!(reqs[1]["input"]["model"], "gpt-2");
        assert_eq!(reqs[1]["input"]["protocol"], "responses");
        assert_eq!(reqs[1].get("key"), None);

        let res = rig.run(&["set-default", word, "--json"])?;
        assert_eq!(
            serde_json::from_str::<Value>(&out(&res))?,
            json!({"default": LAB})
        );
        assert_eq!(rig.requests()?[1], json!({"op": "use", "id": LAB}));
    }

    let res = rig.run(&["show", "sk-typed"])?;
    assert_eq!(code(&res), Some(1));
    assert!(!err(&res).contains("sk-typed"), "{}", err(&res));
    Ok(())
}

#[test]
fn a_name_that_two_providers_share_is_refused() -> R {
    let rig = Rig::new(BUILD)?;
    rig.answer(
        "list",
        json!({"ok": {"providers": [provider(LAB, "Work"), provider(WORK, "work")], "default": LAB}}),
    )?;
    for args in [
        &["update", "WORK", "--key-env", "WORK_KEY"][..],
        &["update", "work", "--key-env", "WORK_KEY", "--no-test"],
        &["test", "Work"],
        &["set-default", "Work"],
        &["show", "Work"],
    ] {
        let res = rig.run(args)?;
        assert_eq!(code(&res), Some(1), "{args:?}");
        assert!(out(&res).is_empty(), "{args:?}");
        assert!(err(&res).contains("Use the id"), "{args:?}: {}", err(&res));
        assert_eq!(ops(&rig.requests()?), ["list"], "{args:?}");
    }

    let res = rig.run(&["update", WORK, "--key-env", "WORK_KEY", "--no-test"])?;
    assert_eq!(code(&res), Some(0), "{}", err(&res));
    let reqs = rig.requests()?;
    assert_eq!(ops(&reqs), ["list", "save"]);
    assert_eq!(reqs[1]["id"], WORK);
    Ok(())
}

#[test]
fn a_new_provider_is_tested_without_saving() -> R {
    let rig = Rig::new(BUILD)?;
    let args = [
        "test",
        "--base-url",
        "http://127.0.0.1:1/v1",
        "--model",
        "m",
    ];
    let res = rig.run(&args)?;
    assert_eq!(code(&res), Some(0), "{}", err(&res));
    let reqs = rig.requests()?;
    assert_eq!(ops(&reqs), ["test"]);
    assert_eq!(reqs[0].get("id"), None);
    assert!(uuid::Uuid::parse_str(reqs[0]["input"]["name"].as_str().unwrap_or("")).is_ok());

    rig.tested(false, false, "Could not reach @name.")?;
    let res = rig.run(&[&args[..], &["--json"]].concat())?;
    assert_eq!(code(&res), Some(1));
    let shown: Value = serde_json::from_str(&out(&res))?;
    assert_eq!(shown["detail"], "Could not reach the endpoint.");
    let text = err(&rig.run(&args)?);
    assert!(text.contains("Could not reach the endpoint."), "{text}");
    Ok(())
}

#[test]
fn a_refusal_is_shown_and_an_unreadable_answer_is_not_repeated() -> R {
    let rig = Rig::new(BUILD)?;
    rig.answer("save", json!({"err": "That name is already used."}))?;
    let res = rig.run(&[&ADD[..], &["--json"]].concat())?;
    assert_eq!(code(&res), Some(1));
    assert!(out(&res).is_empty());
    assert_eq!(err(&res), "That name is already used.\n");

    fs::write(rig.app().join("list"), "panic: sk-raw")?;
    let res = rig.run(&["list"])?;
    assert_eq!(code(&res), Some(1));
    assert!(!err(&res).is_empty() && !err(&res).contains("sk-raw"));
    Ok(())
}

#[test]
fn wrong_use_exits_2_without_repeating_what_was_typed() -> R {
    let rig = Rig::new(BUILD)?;
    let add = |more: &[&'static str]| [&ADD[..], more].concat();
    for args in [
        vec!["sk-typed"],
        vec!["list", "sk-typed"],
        vec!["show"],
        vec!["add", "Work", "--model", "gpt-1"],
        vec!["test", "--model", "gpt-1"],
        vec!["update", "Work"],
        vec!["update", "Work", "--no-test"],
        vec!["show", "Work", "--no-test"],
        add(&["sk-typed"]),
        add(&["--key", "sk-typed"]),
        add(&["--key=sk-typed"]),
        add(&["--sk-typed"]),
        add(&["--protocol", "sk-typed"]),
        add(&["--key-env", "sk-typed"]),
        add(&["--key-env"]),
        add(&["--key-stdin"]),
        add(&["--no-key", "--key-env", "WORK_KEY"]),
    ] {
        let res = rig.run(&args)?;
        assert_eq!(code(&res), Some(2), "{args:?}: {}", err(&res));
        assert!(out(&res).is_empty(), "{args:?}");
        assert!(!err(&res).is_empty(), "{args:?}");
        assert!(!err(&res).contains("sk-typed"), "{args:?}: {}", err(&res));
    }
    assert!(rig.requests()?.is_empty());
    Ok(())
}

#[test]
fn an_app_that_is_too_old_or_missing_is_never_started() -> R {
    for build in ["0.2.19+0123456789.1798566907457", "no build number"] {
        let rig = Rig::new(build)?;
        let res = rig.run(&["list"])?;
        assert_eq!(code(&res), Some(3), "{build}");
        assert!(err(&res).contains("0.2.20"), "{}", err(&res));
        assert!(!rig.app().join("args").exists(), "{build}");
    }
    let rig = Rig::new(BUILD)?;
    for (path, says) in [("sk-typed", "--app"), ("Superaligned.AppImage", ".deb")] {
        let res = rig.run_in(&["list", "--app", path], "")?;
        assert_eq!(code(&res), Some(3), "{path}");
        assert!(err(&res).contains(says), "{}", err(&res));
        assert!(!err(&res).contains("sk-typed"));
    }
    Ok(())
}

#[test]
fn the_app_that_manages_the_cli_is_used_without_a_path() -> R {
    let rig = Rig::new(BUILD)?;
    let state = rig.0.join("home/.superaligned");
    fs::create_dir_all(&state)?;
    fs::write(
        state.join("cli-managed.json"),
        json!({"channel": "production", "appPath": rig.app(), "version": "0.6.45"}).to_string(),
    )?;
    let res = rig.run_in(&["--json"], "")?;
    assert_eq!(code(&res), Some(0), "{}", err(&res));
    assert_eq!(ops(&rig.requests()?), ["list"]);
    Ok(())
}

#[test]
fn an_interrupt_ends_the_wait_for_the_app() -> R {
    let rig = Rig::new(BUILD)?;
    fs::write(rig.app().join("wait"), "")?;
    let child = rig.start(&["list", "--app", "app"], "")?;
    for _ in 0..200 {
        if rig.app().join("args").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let sent = command("kill")
        .args(["-INT", &child.id().to_string()])
        .status()?;
    assert!(sent.success());
    let res = child.wait_with_output()?;
    assert_eq!(code(&res), Some(1));
    assert_eq!(err(&res), "Stopped.\n");
    Ok(())
}
