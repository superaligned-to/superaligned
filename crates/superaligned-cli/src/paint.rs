use std::io::IsTerminal as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint(bool);

impl Paint {
    #[must_use]
    pub fn plain() -> Self {
        Self(false)
    }

    #[must_use]
    pub fn stdout() -> Self {
        Self::detect(std::io::stdout().is_terminal(), |k| std::env::var(k).ok())
    }

    #[must_use]
    pub fn stderr() -> Self {
        Self::detect(std::io::stderr().is_terminal(), |k| std::env::var(k).ok())
    }

    #[must_use]
    pub fn detect(tty: bool, get: impl Fn(&str) -> Option<String>) -> Self {
        let mono = matches!(
            get("SUPERALIGNED_COLOR").as_deref(),
            Some("mono" | "none" | "off")
        );
        let no_color = get("NO_COLOR").is_some_and(|v| !v.is_empty());
        let dumb = get("TERM").as_deref() == Some("dumb");
        #[cfg(windows)]
        let vt_ready = Self::windows_vt_ready(&get);
        #[cfg(not(windows))]
        let vt_ready = true;
        Self(tty && vt_ready && !mono && !no_color && !dumb)
    }

    #[cfg(any(windows, test))]
    fn windows_vt_ready(get: &impl Fn(&str) -> Option<String>) -> bool {
        let nonempty = |k: &str| get(k).is_some_and(|v| !v.is_empty());
        nonempty("WT_SESSION")
            || nonempty("ANSICON")
            || get("ConEmuANSI")
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("ON"))
            || nonempty("TERM_PROGRAM")
            || nonempty("TERM")
            || get("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0")
    }

    #[must_use]
    pub fn enabled(self) -> bool {
        self.0
    }

    fn sgr(self, code: &str, s: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }

    #[must_use]
    pub fn bold(self, s: &str) -> String {
        self.sgr("1", s)
    }

    #[must_use]
    pub fn dim(self, s: &str) -> String {
        self.sgr("2", s)
    }
}

#[cfg(test)]
mod tests {
    use super::Paint;

    #[test]
    fn detect_respects_tty_no_color_dumb_and_superaligned_color() {
        let base = |k: &str| {
            if cfg!(windows) && k == "WT_SESSION" {
                Some("1".to_owned())
            } else {
                None
            }
        };
        assert!(Paint::detect(true, base).enabled());
        assert!(!Paint::detect(false, base).enabled());
        assert!(
            !Paint::detect(true, |k| {
                if k == "NO_COLOR" {
                    Some("1".to_owned())
                } else {
                    base(k)
                }
            })
            .enabled()
        );
        assert!(
            Paint::detect(true, |k| {
                if k == "NO_COLOR" {
                    Some(String::new())
                } else {
                    base(k)
                }
            })
            .enabled()
        );
        assert!(
            !Paint::detect(true, |k| {
                if k == "TERM" {
                    Some("dumb".to_owned())
                } else {
                    base(k)
                }
            })
            .enabled()
        );
        for off in ["mono", "none", "off"] {
            assert!(
                !Paint::detect(true, |k| {
                    if k == "SUPERALIGNED_COLOR" {
                        Some(off.to_owned())
                    } else {
                        base(k)
                    }
                })
                .enabled()
            );
        }
        #[cfg(windows)]
        assert!(!Paint::detect(true, |_| None).enabled());
    }

    #[test]
    fn windows_vt_gate_checks_known_vt_env_vars() {
        assert!(!Paint::windows_vt_ready(&|_| None));
        assert!(!Paint::windows_vt_ready(&|k| {
            (k == "ConEmuANSI").then(|| "OFF".to_owned())
        }));
        assert!(!Paint::windows_vt_ready(&|k| {
            (k == "CLICOLOR_FORCE").then(|| "0".to_owned())
        }));
        for (key, val) in [
            ("WT_SESSION", "abc"),
            ("ANSICON", "1"),
            ("ConEmuANSI", "ON"),
            ("TERM_PROGRAM", "WezTerm"),
            ("TERM", "xterm-256color"),
            ("CLICOLOR_FORCE", "1"),
        ] {
            assert!(
                Paint::windows_vt_ready(&|k| (k == key).then(|| val.to_owned())),
                "{key}={val} should enable VT"
            );
        }
    }

    #[test]
    fn plain_emits_no_escape_codes_and_tty_bolds() {
        assert_eq!(Paint::plain().bold("Usage:"), "Usage:");
        let tty = Paint::detect(true, |k| {
            if cfg!(windows) && k == "WT_SESSION" {
                Some("1".to_owned())
            } else {
                None
            }
        });
        assert_eq!(tty.bold("Usage:"), "\x1b[1mUsage:\x1b[0m");
    }
}
