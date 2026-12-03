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
        Self(tty && !mono && !no_color && !dumb)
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
        assert!(Paint::detect(true, |_| None).enabled());
        assert!(!Paint::detect(false, |_| None).enabled());
        assert!(!Paint::detect(true, |k| (k == "NO_COLOR").then(|| "1".to_owned())).enabled());
        assert!(Paint::detect(true, |k| (k == "NO_COLOR").then(String::new)).enabled());
        assert!(!Paint::detect(true, |k| (k == "TERM").then(|| "dumb".to_owned())).enabled());
        for off in ["mono", "none", "off"] {
            assert!(
                !Paint::detect(true, |k| {
                    (k == "SUPERALIGNED_COLOR").then(|| off.to_owned())
                })
                .enabled()
            );
        }
    }

    #[test]
    fn plain_emits_no_escape_codes_and_tty_bolds() {
        assert_eq!(Paint::plain().bold("Usage:"), "Usage:");
        assert_eq!(
            Paint::detect(true, |_| None).bold("Usage:"),
            "\x1b[1mUsage:\x1b[0m"
        );
    }
}
