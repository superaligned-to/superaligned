pub fn index_of(argv: &[String], name: &str) -> Option<usize> {
    argv.iter().position(|a| a == name)
}

pub fn has(argv: &[String], name: &str) -> bool {
    index_of(argv, name).is_some()
}

pub fn flag_value(argv: &[String], flag: &str) -> Option<String> {
    let i = index_of(argv, flag)?;
    let val = argv.get(i + 1)?;
    if val.starts_with("--") {
        return None;
    }
    Some(val.clone())
}

pub fn read_flag(argv: &[String], name: &str) -> Result<Option<String>, String> {
    let flag = format!("--{name}");
    let Some(i) = index_of(argv, &flag) else {
        return Ok(None);
    };
    match argv.get(i + 1) {
        Some(v) if !v.starts_with("--") => Ok(Some(v.clone())),
        _ => Err(format!("--{name} requires a value")),
    }
}

pub fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

pub fn parse_long(
    argv: &[String],
    valued: &[&str],
    bare: &[&str],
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
}
