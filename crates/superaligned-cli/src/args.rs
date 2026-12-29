pub fn index_of(argv: &[String], name: &str) -> Option<usize> {
    argv.iter().position(|a| a == name)
}

pub fn has(argv: &[String], name: &str) -> bool {
    index_of(argv, name).is_some()
}

pub(crate) fn without(argv: &[String], name: &str) -> Vec<String> {
    argv.iter().filter(|a| *a != name).cloned().collect()
}

pub fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn parse_bool_literal(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

pub fn parse_bool_value(flag_name: &str, raw: &str) -> Result<bool, String> {
    parse_bool_literal(raw)
        .ok_or_else(|| format!("{flag_name} takes a boolean (true/false, 1/0, yes/no)"))
}

pub fn parse_long(
    argv: &[String],
    valued: &[&str],
    bare: &[&str],
) -> Result<Vec<(String, String)>, String> {
    parse_long_with_bools(argv, valued, bare, &[])
}

pub fn parse_long_with_bools(
    argv: &[String],
    valued: &[&str],
    bare: &[&str],
    bools: &[&str],
) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        if !tok.starts_with("--") {
            return Err(format!("unexpected argument: {tok}"));
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |e| &tok[..e]);
        if bools.contains(&name) {
            let val = match eq {
                Some(e) => {
                    let raw = &tok[e + 1..];
                    if raw.trim().is_empty() {
                        return Err(format!("{name} takes a boolean (true/false, 1/0, yes/no)"));
                    }
                    parse_bool_value(name, raw)?
                }
                None => match argv.get(i).and_then(|next| parse_bool_literal(next)) {
                    Some(b) => {
                        i += 1;
                        b
                    }
                    None => true,
                },
            };
            out.push((
                name.to_owned(),
                if val { "true" } else { "false" }.to_owned(),
            ));
            continue;
        }
        if let Some(stripped) = name.strip_prefix("--no-") {
            let canonical = format!("--{stripped}");
            if bools.contains(&canonical.as_str()) {
                if eq.is_some() {
                    return Err(format!("{name} takes no value"));
                }
                out.push((canonical, "false".to_owned()));
                continue;
            }
        }
        let is_bare = bare.contains(&name);
        if !is_bare && !valued.contains(&name) {
            return Err(format!("unknown flag: {name}"));
        }
        if is_bare {
            if eq.is_some() {
                return Err(format!("{name} takes no value"));
            }
            out.push((name.to_owned(), String::new()));
            continue;
        }
        let val = match eq {
            Some(e) => Some(tok[e + 1..].to_owned()),
            None => match argv.get(i) {
                Some(n) if !n.starts_with("--") => {
                    i += 1;
                    Some(n.clone())
                }
                _ => None,
            },
        };
        match val {
            Some(v) if !v.is_empty() => out.push((name.to_owned(), v)),
            _ => return Err(format!("{name} requires a value")),
        }
    }
    Ok(out)
}

pub fn last_of<'a>(parsed: &'a [(String, String)], name: &str) -> Option<&'a str> {
    parsed
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

pub(crate) type MixedArgs = (Vec<String>, Vec<(String, String)>);

pub(crate) fn parse_mixed(
    rest: &[String],
    valued: &[&str],
    bare: &[&str],
) -> Result<MixedArgs, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut flags: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let tok = rest[i].as_str();
        i += 1;
        if tok == "--" {
            pos.extend(rest[i..].iter().cloned());
            break;
        }
        if tok == "-h" {
            flags.push(("--help".to_owned(), String::new()));
            continue;
        }
        if !tok.starts_with("--") {
            pos.push(tok.to_owned());
            continue;
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |e| &tok[..e]);
        let is_bare = bare.contains(&name);
        if !is_bare && !valued.contains(&name) {
            return Err(format!("unknown flag: {name}"));
        }
        if is_bare {
            if eq.is_some() {
                return Err(format!("{name} takes no value"));
            }
            flags.push((name.to_owned(), String::new()));
            continue;
        }
        let val = match eq {
            Some(e) => Some(tok[e + 1..].to_owned()),
            None => match rest.get(i) {
                Some(n) if !n.starts_with("--") => {
                    i += 1;
                    Some(n.clone())
                }
                _ => None,
            },
        };
        match val {
            Some(v) if !v.is_empty() => flags.push((name.to_owned(), v)),
            _ => return Err(format!("{name} requires a value")),
        }
    }
    Ok((pos, flags))
}

pub fn strip_config(argv: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut config: Option<String> = None;
    let mut rest = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            rest.extend(argv[i..].iter().cloned());
            break;
        }
        if arg == "--config" {
            match argv.get(i + 1) {
                Some(v) if !v.is_empty() && !v.starts_with("--") => {
                    config = Some(v.clone());
                    i += 2;
                    continue;
                }
                _ => return Err("--config requires a path".to_owned()),
            }
        }
        if let Some(v) = arg.strip_prefix("--config=") {
            if v.is_empty() {
                return Err("--config requires a path".to_owned());
            }
            config = Some(v.to_owned());
            i += 1;
            continue;
        }
        rest.push(argv[i].clone());
        i += 1;
    }
    Ok((config, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        strs(items)
    }

    #[test]
    fn long_flags_take_both_spellings_and_reject_everything_else() {
        let ok = parse_long(
            &v(&["--a", "1", "--b=2", "--bare"]),
            &["--a", "--b"],
            &["--bare"],
        );
        assert_eq!(
            ok,
            Ok(vec![
                ("--a".to_owned(), "1".to_owned()),
                ("--b".to_owned(), "2".to_owned()),
                ("--bare".to_owned(), String::new()),
            ])
        );
        assert_eq!(
            parse_long(&v(&["x"]), &["--a"], &[]),
            Err("unexpected argument: x".to_owned())
        );
        assert_eq!(
            parse_long(&v(&["--z"]), &["--a"], &[]),
            Err("unknown flag: --z".to_owned())
        );
        assert_eq!(
            parse_long(&v(&["--a"]), &["--a"], &[]),
            Err("--a requires a value".to_owned())
        );
        assert_eq!(
            parse_long(&v(&["--a", "--b"]), &["--a", "--b"], &[]),
            Err("--a requires a value".to_owned())
        );
        assert_eq!(
            parse_long(&v(&["--a="]), &["--a"], &[]),
            Err("--a requires a value".to_owned())
        );
        assert_eq!(
            parse_long(&v(&["--bare=1"]), &[], &["--bare"]),
            Err("--bare takes no value".to_owned())
        );
    }

    #[test]
    fn strip_config_extracts_both_spellings_anywhere_and_rejects_empty() {
        assert_eq!(
            strip_config(&v(&["--config", "/a.toml", "serve"])),
            Ok((Some("/a.toml".to_owned()), v(&["serve"])))
        );
        assert_eq!(
            strip_config(&v(&["serve", "--config=/b.toml"])),
            Ok((Some("/b.toml".to_owned()), v(&["serve"])))
        );
        assert_eq!(
            strip_config(&v(&[
                "--config",
                "/a.toml",
                "init",
                "--config=/b.toml",
                "--yes"
            ])),
            Ok((Some("/b.toml".to_owned()), v(&["init", "--yes"])))
        );
        assert_eq!(
            strip_config(&v(&["serve", "--config"])),
            Err("--config requires a path".to_owned())
        );
        assert_eq!(
            strip_config(&v(&["serve", "--config="])),
            Err("--config requires a path".to_owned())
        );
        assert_eq!(
            strip_config(&v(&["--config", "--help"])),
            Err("--config requires a path".to_owned())
        );
        assert_eq!(
            strip_config(&v(&[
                "remember",
                "--",
                "Use",
                "--config",
                "/etc/superaligned.toml"
            ])),
            Ok((
                None,
                v(&[
                    "remember",
                    "--",
                    "Use",
                    "--config",
                    "/etc/superaligned.toml"
                ])
            ))
        );
        assert_eq!(
            strip_config(&v(&[
                "--config",
                "/a.toml",
                "remember",
                "--",
                "--config=/b.toml"
            ])),
            Ok((
                Some("/a.toml".to_owned()),
                v(&["remember", "--", "--config=/b.toml"])
            ))
        );
    }

    #[test]
    fn boolean_flags_accept_bare_equals_space_and_no_prefix_and_reject_invalid() {
        let ok = parse_long_with_bools(
            &v(&[
                "--strict-workspace=false",
                "--include-archived",
                "--no-include-context",
                "--include-source=0",
                "--trace=yes",
                "--with-memories=no",
                "--strict-workspace=1",
                "--strict-workspace",
                "false",
                "--trace",
                "TRUE",
                "--limit",
                "5",
            ]),
            &["--limit"],
            &["--json"],
            &[
                "--strict-workspace",
                "--include-archived",
                "--include-context",
                "--include-source",
                "--trace",
                "--with-memories",
            ],
        );
        assert_eq!(
            ok,
            Ok(vec![
                ("--strict-workspace".to_owned(), "false".to_owned()),
                ("--include-archived".to_owned(), "true".to_owned()),
                ("--include-context".to_owned(), "false".to_owned()),
                ("--include-source".to_owned(), "false".to_owned()),
                ("--trace".to_owned(), "true".to_owned()),
                ("--with-memories".to_owned(), "false".to_owned()),
                ("--strict-workspace".to_owned(), "true".to_owned()),
                ("--strict-workspace".to_owned(), "false".to_owned()),
                ("--trace".to_owned(), "true".to_owned()),
                ("--limit".to_owned(), "5".to_owned()),
            ])
        );
        assert_eq!(
            parse_long_with_bools(
                &v(&["--strict-workspace=maybe"]),
                &[],
                &[],
                &["--strict-workspace"]
            ),
            Err("--strict-workspace takes a boolean (true/false, 1/0, yes/no)".to_owned())
        );
        assert_eq!(
            parse_long_with_bools(
                &v(&["--strict-workspace="]),
                &[],
                &[],
                &["--strict-workspace"]
            ),
            Err("--strict-workspace takes a boolean (true/false, 1/0, yes/no)".to_owned())
        );
        assert_eq!(
            parse_long_with_bools(
                &v(&["--strict-workspace=   "]),
                &[],
                &[],
                &["--strict-workspace"]
            ),
            Err("--strict-workspace takes a boolean (true/false, 1/0, yes/no)".to_owned())
        );
        assert!(parse_bool_value("--strict-workspace", "").is_err());
        assert!(parse_bool_value("--strict-workspace", "   ").is_err());
        assert_eq!(
            parse_long_with_bools(
                &v(&["--no-strict-workspace=true"]),
                &[],
                &[],
                &["--strict-workspace"]
            ),
            Err("--no-strict-workspace takes no value".to_owned())
        );
        assert_eq!(
            parse_long_with_bools(&v(&["--no-bogus"]), &[], &[], &["--strict-workspace"]),
            Err("unknown flag: --no-bogus".to_owned())
        );
        assert_eq!(
            parse_long_with_bools(
                &v(&["--include-archived", "extra"]),
                &[],
                &[],
                &["--include-archived"]
            ),
            Err("unexpected argument: extra".to_owned())
        );
    }

    #[test]
    fn mixed_args_handle_end_of_flags_and_stdin_dash() {
        let got = parse_mixed(
            &v(&["--type", "fact", "-", "--", "--literal", "words"]),
            &["--type"],
            &[],
        );
        assert_eq!(
            got,
            Ok((
                v(&["-", "--literal", "words"]),
                vec![("--type".to_owned(), "fact".to_owned())],
            ))
        );
    }
}
