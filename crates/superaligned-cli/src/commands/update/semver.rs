use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreId {
    Num(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Num(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let body = trimmed.strip_prefix('v').unwrap_or(trimmed);
        let without_build = match body.split_once('+') {
            Some((head, build)) => {
                if build.is_empty()
                    || !build
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                {
                    return Err(format!("invalid version: {raw}"));
                }
                head
            }
            None => body,
        };
        let (core, pre_raw) = match without_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let parse_num = |seg: Option<&str>| -> Result<u64, String> {
            let s = seg.ok_or_else(|| format!("invalid version: {raw}"))?;
            if s.is_empty()
                || (s.len() > 1 && s.starts_with('0'))
                || !s.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(format!("invalid version: {raw}"));
            }
            s.parse::<u64>()
                .map_err(|_| format!("invalid version: {raw}"))
        };
        let major = parse_num(parts.next())?;
        let minor = parse_num(parts.next())?;
        let patch = parse_num(parts.next())?;
        if parts.next().is_some() {
            return Err(format!("invalid version: {raw}"));
        }
        let mut pre = Vec::new();
        if let Some(p) = pre_raw {
            if p.is_empty() {
                return Err(format!("invalid version: {raw}"));
            }
            for seg in p.split('.') {
                if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(format!("invalid version: {raw}"));
                }
                if seg.bytes().all(|b| b.is_ascii_digit()) {
                    if seg.len() > 1 && seg.starts_with('0') {
                        return Err(format!("invalid version: {raw}"));
                    }
                    let n = seg
                        .parse::<u64>()
                        .map_err(|_| format!("invalid version: {raw}"))?;
                    pre.push(PreId::Num(n));
                } else {
                    pre.push(PreId::Alpha(seg.to_owned()));
                }
            }
        }
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-")?;
            for (idx, part) in self.pre.iter().enumerate() {
                if idx > 0 {
                    write!(f, ".")?;
                }
                match part {
                    PreId::Num(n) => write!(f, "{n}")?,
                    PreId::Alpha(s) => write!(f, "{s}")?,
                }
            }
        }
        Ok(())
    }
}
