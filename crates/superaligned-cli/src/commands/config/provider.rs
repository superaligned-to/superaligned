use std::io::{IsTerminal as _, Read as _};
use std::path::Path;
use std::time::Duration;

use rprompts::password;
use serde_json::{Value, json};

use crate::args::{has, last_of, parse_mixed};
use crate::commands::init_wizard::is_interactive;
use crate::desktop::{DesktopError, ask, find};
use crate::harness::settings::env_trimmed;
use crate::help::for_topic;
use crate::result::CommandResult;
use crate::sys::Sys;

const LIMIT: Duration = Duration::from_secs(30);
const TEST_LIMIT: Duration = Duration::from_secs(300);
const PROTOCOLS: [&str; 3] = ["chat-completions", "responses", "messages"];
const FIELDS: [(&str, &str); 4] = [
    ("--name", "name"),
    ("--protocol", "protocol"),
    ("--base-url", "url"),
    ("--model", "model"),
];
const VALUED: [&str; 6] = [
    "--name",
    "--app",
    "--base-url",
    "--model",
    "--protocol",
    "--key-env",
];
const BARE: [&str; 4] = ["--no-test", "--json", "--key-stdin", "--no-key"];
const KEY_OPTIONS: [&str; 3] = ["--key-stdin", "--key-env", "--no-key"];

struct Failure {
    code: u32,
    text: String,
}

impl From<DesktopError> for Failure {
    fn from(err: DesktopError) -> Self {
        match err {
            DesktopError::Unusable(text) => Self { code: 3, text },
            DesktopError::Refused(text) => Self { code: 1, text },
        }
    }
}

fn wrong_use(text: &str) -> Failure {
    Failure {
        code: 2,
        text: format!("{text}. See `superaligned config provider --help`."),
    }
}

fn text<'a>(val: &'a Value, field: &str) -> &'a str {
    val[field].as_str().unwrap_or_default()
}

fn plain(line: &str) -> String {
    line.replace(char::is_control, " ")
}

fn report(is_ok: bool, as_json: bool, val: &Value, lines: &[String]) -> CommandResult {
    let json =
        as_json.then(|| serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string()));
    let lines = lines.iter().map(|l| plain(l)).collect();
    if is_ok {
        return CommandResult::ok(json.map_or(lines, |j| vec![j]));
    }
    CommandResult {
        exit_code: 1,
        out: json.into_iter().collect(),
        err: lines,
    }
}

fn details(p: &Value) -> Vec<String> {
    let key = match (p["hasKey"] == true, p["needsKey"] == true) {
        (true, _) => "saved",
        (false, true) => "missing on this computer",
        (false, false) => "not needed",
    };
    [
        ("id", text(p, "id")),
        ("model", text(p, "model")),
        ("address", text(p, "url")),
        ("protocol", text(p, "protocol")),
        ("key", key),
    ]
    .map(|(name, val)| format!("  {name}: {val}"))
    .to_vec()
}

fn listed(list: &Value, p: &Value) -> Vec<String> {
    let mark = if list["default"] == p["id"] {
        " (default)"
    } else {
        ""
    };
    let mut lines = vec![format!("{}{mark}", text(p, "name"))];
    lines.extend(details(p));
    lines
}

fn providers(list: &Value) -> &[Value] {
    list["providers"].as_array().map_or(&[], Vec::as_slice)
}

fn pick<'a>(list: &'a Value, word: &str) -> Result<&'a Value, Failure> {
    let all = providers(list);
    if let Some(p) = all.iter().find(|p| p["id"] == word) {
        return Ok(p);
    }
    let name = word.trim().to_lowercase();
    let mut named = all
        .iter()
        .filter(|p| text(p, "name").to_lowercase() == name);
    let msg = match (named.next(), named.next()) {
        (Some(p), None) => return Ok(p),
        (None, _) => {
            "No provider has this id or name. `superaligned config provider list` shows all."
        }
        _ => {
            "More than one provider has this name. Use the id from `superaligned config provider list`."
        }
    };
    Err(Failure {
        code: 1,
        text: msg.to_owned(),
    })
}

fn ask_key(question: &str) -> Result<String, Failure> {
    password(question).interact().map_err(|e| Failure {
        code: 1,
        text: if e.is_cancelled() {
            "Stopped.".to_owned()
        } else {
            e.to_string()
        },
    })
}

fn read_key(
    flags: &[(String, String)],
    can_skip: bool,
    sys: &Sys,
) -> Result<Option<String>, Failure> {
    if last_of(flags, "--no-key").is_some() {
        return Ok(Some(String::new()));
    }
    if let Some(name) = last_of(flags, "--key-env") {
        return env_trimmed(&sys.env, name)
            .map(Some)
            .ok_or_else(|| wrong_use("The variable named with --key-env is not set"));
    }
    let has_terminal = std::io::stdin().is_terminal();
    let can_ask = has_terminal && is_interactive(&sys.env);
    if last_of(flags, "--key-stdin").is_none() {
        if !can_skip || !can_ask {
            return Ok(None);
        }
        let key = ask_key("API key (Enter to skip)")?;
        return Ok(Some(key.trim().to_owned()).filter(|k| !k.is_empty()));
    }
    let raw = if can_ask {
        ask_key("API key")?
    } else if has_terminal {
        return Err(wrong_use(
            "--key-stdin cannot ask for the key here. Pipe it in or use --key-env",
        ));
    } else {
        let mut raw = String::new();
        std::io::stdin()
            .read_to_string(&mut raw)
            .map_err(|_| wrong_use("The key on stdin cannot be read"))?;
        raw
    };
    match raw.trim() {
        "" => Err(wrong_use("There is no key on stdin")),
        key => Ok(Some(key.to_owned())),
    }
}

fn request(op: &str, id: Option<&str>, input: &Value, key: Option<&str>) -> Value {
    let mut req = json!({ "op": op, "input": input });
    if let Some(id) = id {
        req["id"] = id.into();
    }
    if let Some(key) = key {
        req["key"] = key.into();
    }
    req
}

fn check(cmd: &str, words: &[String], flags: &[(String, String)]) -> Result<(), Failure> {
    let given = |name: &str| last_of(flags, name).is_some();
    let keys = KEY_OPTIONS.iter().filter(|o| given(o)).count();
    if words.len() > usize::from(cmd != "list") {
        return Err(wrong_use(
            "There is a word too many. Put a name with spaces in quotes",
        ));
    }
    if words.is_empty() && !matches!(cmd, "list" | "test") {
        return Err(wrong_use(if cmd == "add" {
            "The name of the provider is missing"
        } else {
            "The id or name of the provider is missing"
        }));
    }
    if (cmd == "add" || words.is_empty() && cmd == "test")
        && !(given("--base-url") && given("--model"))
    {
        return Err(wrong_use("A new provider needs --base-url and --model"));
    }
    if cmd == "update" && keys == 0 && !FIELDS.iter().any(|(o, _)| given(o)) {
        return Err(wrong_use("There is nothing to change"));
    }
    if keys > 1 {
        return Err(wrong_use(
            "Use only one of --key-stdin, --key-env and --no-key",
        ));
    }
    if last_of(flags, "--protocol").is_some_and(|p| !PROTOCOLS.contains(&p)) {
        return Err(wrong_use(
            "--protocol is chat-completions, responses or messages",
        ));
    }
    Ok(())
}

async fn change(
    cmd: &str,
    word: Option<&str>,
    flags: &[(String, String)],
    key: Option<&str>,
    bin: &Path,
) -> Result<CommandResult, Failure> {
    let as_json = last_of(flags, "--json").is_some();
    let saved = match word {
        Some(word) if cmd != "add" => {
            let list = ask(bin, &json!({"op": "list"}), LIMIT).await?;
            Some(pick(&list, word)?.clone())
        }
        _ => None,
    };
    let mut input = match &saved {
        Some(p) => json!({
            "name": p["name"], "protocol": p["protocol"], "url": p["url"],
            "model": p["model"], "tools": p["tools"]
        }),
        None => json!({
            "name": word.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned),
            "protocol": PROTOCOLS[0], "tools": true
        }),
    };
    for (option, field) in FIELDS {
        if let Some(val) = last_of(flags, option) {
            input[field] = val.trim().into();
        }
    }
    let id = saved.as_ref().map(|p| text(p, "id"));
    let has_new_connection = key.is_some()
        || saved.as_ref().is_none_or(|p| {
            ["protocol", "url", "model"]
                .iter()
                .any(|field| p[field] != input[field])
        });

    let mut tested = Value::Null;
    if cmd == "test" || has_new_connection && last_of(flags, "--no-test").is_none() {
        tested = ask(bin, &request("test", id, &input, key), TEST_LIMIT).await?;
    }
    if word.is_none()
        && let Some(detail) = tested.get_mut("detail")
    {
        let shown = detail.as_str().unwrap_or_default();
        *detail = shown.replace(text(&input, "name"), "the endpoint").into();
    }
    let has_failed = !tested.is_null() && tested["ok"] != true;
    let detail = text(&tested, "detail");
    let result = if has_failed {
        format!("The test failed: {detail}")
    } else if tested["tools"] == true {
        "The test passed, replies and tools work.".to_owned()
    } else {
        format!("The model replies, but tools do not work: {detail}")
    };
    if cmd == "test" {
        return Ok(report(!has_failed, as_json, &tested, &[result]));
    }
    if has_failed {
        let hint = "Nothing was saved. Add --no-test to save it anyway.".to_owned();
        let val = json!({"provider": null, "test": tested});
        return Ok(report(false, as_json, &val, &[result, hint]));
    }
    if !tested.is_null() {
        input["tools"] = tested["tools"].clone();
    }

    let now = ask(bin, &request("save", id, &input, key), LIMIT).await?;
    let mut lines = vec![format!("Saved {}", text(&now, "name"))];
    lines.extend(details(&now));
    if !tested.is_null() {
        lines.push(result);
    }
    let had_key = saved.is_some_and(|p| p["hasKey"] == true);
    if had_key && key.is_none() && now["hasKey"] != true {
        lines.push("The saved key was removed because the address changed.".to_owned());
    }
    let val = json!({"provider": now, "test": tested});
    Ok(report(true, as_json, &val, &lines))
}

async fn run(cmd: &str, rest: &[String], sys: &Sys) -> Result<CommandResult, Failure> {
    let (valued, bare): (&[&str], &[&str]) = match cmd {
        "list" | "show" | "set-default" => (&["--app"], &["--json"]),
        "add" => (&VALUED[1..], &BARE),
        "update" => (&VALUED, &BARE),
        "test" => (&VALUED[1..], &BARE[1..]),
        _ => return Err(wrong_use("Unknown command")),
    };
    let (words, flags) = parse_mixed(rest, valued, bare)
        .map_err(|e| wrong_use(e.split(':').next().unwrap_or_default()))?;
    check(cmd, &words, &flags)?;
    let word = words.first().map(String::as_str);
    let as_json = last_of(&flags, "--json").is_some();
    let bin = find(last_of(&flags, "--app"), sys)?;
    if matches!(cmd, "add" | "update" | "test") {
        let key = read_key(&flags, cmd == "add" && !as_json, sys)?;
        return change(cmd, word, &flags, key.as_deref(), &bin).await;
    }

    let list = ask(&bin, &json!({"op": "list"}), LIMIT).await?;
    let Some(word) = word else {
        let mut lines: Vec<String> = providers(&list)
            .iter()
            .flat_map(|p| listed(&list, p))
            .collect();
        if lines.is_empty() {
            lines.push("There are no providers yet.".to_owned());
        }
        return Ok(report(true, as_json, &list, &lines));
    };
    let p = pick(&list, word)?;
    if cmd == "show" {
        let mut val = p.clone();
        val["default"] = json!(list["default"] == p["id"]);
        return Ok(report(true, as_json, &val, &listed(&list, p)));
    }
    let used = ask(&bin, &json!({"op": "use", "id": p["id"]}), LIMIT).await?;
    let line = format!("New chats start with {}", text(p, "name"));
    Ok(report(true, as_json, &used, &[line]))
}

pub(super) async fn run_provider(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(for_topic("config provider"));
    }
    let (cmd, rest) = match argv.split_first() {
        Some((cmd, rest)) if !cmd.starts_with('-') => (cmd.as_str(), rest),
        _ => ("list", argv),
    };
    run(cmd, rest, sys).await.unwrap_or_else(|e| CommandResult {
        exit_code: e.code,
        out: Vec::new(),
        err: vec![plain(&e.text)],
    })
}
