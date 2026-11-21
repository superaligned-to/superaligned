pub const PG: &str = "18.6.1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    pub version: &'static str,
    pub target: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

impl Pin {
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://github.com/theseus-rs/postgresql-binaries/releases/download/{v}/{f}",
            v = self.version,
            f = self.file()
        )
    }

    #[must_use]
    pub fn file(&self) -> String {
        format!("postgresql-{}-{}.tar.gz", self.version, self.target)
    }

    #[must_use]
    pub fn major(&self) -> u32 {
        major_of(self.version).unwrap_or(0)
    }
}

#[must_use]
pub fn major_of(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

pub const PINS: [Pin; 7] = [
    Pin {
        version: PG,
        target: "aarch64-apple-darwin",
        sha256: "89e91cc80650a43d22c018b95ca356a0c9e15838a1182fed2880bfb5d7d9c9a6",
        size: 88_814_625,
    },
    Pin {
        version: PG,
        target: "x86_64-apple-darwin",
        sha256: "4229812543e19c91864ebdf5d8f78883c5816d51d4cc5d065298260c1f64d37e",
        size: 92_085_423,
    },
    Pin {
        version: PG,
        target: "x86_64-unknown-linux-gnu",
        sha256: "e84b02dd8d0ce5879fb697330a789231c8b8f8d958dae3ad4d90fecc710b1315",
        size: 40_484_450,
    },
    Pin {
        version: PG,
        target: "aarch64-unknown-linux-gnu",
        sha256: "1ab47fa2f06ff70454309ad02e5d89c46488300d43977231481fd6b160b9d556",
        size: 39_898_635,
    },
    Pin {
        version: PG,
        target: "x86_64-unknown-linux-musl",
        sha256: "80287b4596d427cf8456eb946c44b1607b3d2f0a0ad48ffe26dde0068bee5ff3",
        size: 103_329_897,
    },
    Pin {
        version: PG,
        target: "aarch64-unknown-linux-musl",
        sha256: "d33d7d3249d7cf7ae72f35aaa20e46d30bdc1c17f4d102b2b3a39d618848ea8b",
        size: 101_544_928,
    },
    Pin {
        version: PG,
        target: "x86_64-pc-windows-msvc",
        sha256: "0c0c845626ed77c605d716051c9e8df3368d07fbbd9f61ea39a4c5c0536fde7e",
        size: 48_696_865,
    },
];

#[must_use]
pub fn pin(target: &str) -> Option<Pin> {
    PINS.iter().copied().find(|p| p.target == target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pin_is_the_current_release_with_a_full_digest() {
        for p in PINS {
            assert_eq!(p.version, PG);
            assert_eq!(p.sha256.len(), 64, "{}", p.target);
            assert!(
                p.sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
            assert!(p.size > 30_000_000, "{}", p.target);
        }
        let mut targets: Vec<&str> = PINS.iter().map(|p| p.target).collect();
        targets.sort_unstable();
        targets.dedup();
        assert_eq!(targets.len(), PINS.len());
    }

    #[test]
    fn a_pin_names_the_theseus_asset() {
        let p = pin("aarch64-apple-darwin").unwrap_or_else(|| panic!("no darwin pin"));
        assert_eq!(
            p.url(),
            "https://github.com/theseus-rs/postgresql-binaries/releases/download/18.6.1/postgresql-18.6.1-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(p.major(), 18);
        let w = pin("x86_64-pc-windows-msvc").unwrap_or_else(|| panic!("no windows pin"));
        assert_eq!(
            w.url(),
            "https://github.com/theseus-rs/postgresql-binaries/releases/download/18.6.1/postgresql-18.6.1-x86_64-pc-windows-msvc.tar.gz"
        );
        assert_eq!(
            w.sha256,
            "0c0c845626ed77c605d716051c9e8df3368d07fbbd9f61ea39a4c5c0536fde7e"
        );
        assert_eq!(pin("aarch64-pc-windows-msvc"), None);
        assert_eq!(major_of("17\n"), Some(17));
        assert_eq!(major_of("x"), None);
    }
}
