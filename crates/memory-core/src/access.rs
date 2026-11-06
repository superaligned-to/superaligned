/// A request's resolved authority to use the memory engine.
///
/// Composition layers resolve transport and identity policy into this value
/// once, then pass it through engine operations. It contains no policy for
/// interpreting namespace names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessContext<'a> {
    pub token_id: &'a str,
    pub read_namespaces: &'a [String],
    pub write_namespace: &'a str,
    pub capabilities: Capabilities,
}

/// Generic operation capabilities granted by the composition layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub admin: bool,
    pub maintain: bool,
}

impl AccessContext<'_> {
    #[must_use]
    pub fn can_read(&self, namespace: &str) -> bool {
        self.read_namespaces
            .iter()
            .any(|authorized| authorized == namespace)
    }

    #[must_use]
    pub fn can_write(&self, namespace: &str) -> bool {
        self.write_namespace == namespace
    }
}

#[cfg(test)]
mod tests {
    use super::{AccessContext, Capabilities};

    #[test]
    fn reads_are_limited_to_the_exact_authorized_set() {
        let namespaces = ["alpha".to_owned(), "project-bob".to_owned()];
        let access = AccessContext {
            token_id: "token",
            read_namespaces: &namespaces,
            write_namespace: "alpha",
            capabilities: Capabilities {
                admin: false,
                maintain: false,
            },
        };

        assert!(access.can_read("alpha"));
        assert!(access.can_read("project-bob"));
        assert!(!access.can_read("project-alice"));
    }

    #[test]
    fn writes_are_limited_to_the_resolved_namespace() {
        let namespaces = ["alpha".to_owned(), "beta".to_owned()];
        let access = AccessContext {
            token_id: "token",
            read_namespaces: &namespaces,
            write_namespace: "beta",
            capabilities: Capabilities {
                admin: false,
                maintain: false,
            },
        };

        assert!(access.can_write("beta"));
        assert!(!access.can_write("alpha"));
        assert!(!access.can_write("project-bob"));
    }
}
