use serde::Serialize;

/// One source of a memory to write. It needs a quote, an id or a url.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Source {
    /// What the source is, such as `slack`, `email`, `doc` or `meeting`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The source's id in its own system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The http or https address of the source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Its title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who said or wrote it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The channel, thread or folder it sits in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// When it was said, as an ISO 8601 instant. The server defaults it to now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    /// The exact words the memory rests on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    /// The id of the conversation turn it came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

impl Source {
    /// An empty source. Set a quote, an id or a url before writing it.
    pub fn new() -> Self {
        Self::default()
    }

    /// What the source is, such as `slack`, `email`, `doc` or `meeting`.
    #[must_use]
    pub fn kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = Some(kind.into());
        self
    }

    /// The source's id in its own system.
    #[must_use]
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// The http or https address of the source.
    #[must_use]
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Its title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Who said or wrote it.
    #[must_use]
    pub fn author(mut self, author: impl Into<String>) -> Self {
        self.author = Some(author.into());
        self
    }

    /// The channel, thread or folder it sits in.
    #[must_use]
    pub fn channel(mut self, channel: impl Into<String>) -> Self {
        self.channel = Some(channel.into());
        self
    }

    /// When it was said, as an ISO 8601 instant.
    #[must_use]
    pub fn observed_at(mut self, instant: impl Into<String>) -> Self {
        self.observed_at = Some(instant.into());
        self
    }

    /// The exact words the memory rests on, at most 2000 characters.
    #[must_use]
    pub fn quote(mut self, quote: impl Into<String>) -> Self {
        self.quote = Some(quote.into());
        self
    }

    /// The id of the conversation turn it came from.
    #[must_use]
    pub fn turn_id(mut self, turn: impl Into<String>) -> Self {
        self.turn_id = Some(turn.into());
        self
    }
}

/// How a memory relates to the target of a [`Link`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum LinkKind {
    /// It backs the target up.
    Supports,
    /// It disagrees with the target.
    Contradicts,
    /// It adds detail to the target.
    Elaborates,
    /// It corrects the target.
    Corrects,
    /// A named relation; the link carries its label.
    Relation,
}

/// An edge to write from a memory to a stored memory.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Link {
    /// How the memory relates to the target.
    pub kind: LinkKind,
    /// The id of the stored memory it points at.
    pub target_id: String,
    /// The name of a relation link, such as `rests_on`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// How much the edge is worth, from 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
}

impl Link {
    /// A link of this kind to a stored memory. Use [`Link::relation`] for a named relation.
    pub fn new(kind: LinkKind, target_id: impl Into<String>) -> Self {
        Self {
            kind,
            target_id: target_id.into(),
            label: None,
            weight: None,
        }
    }

    /// A named relation to a stored memory. The label holds letters, digits,
    /// underscores, hyphens and dots, at most 64 characters.
    pub fn relation(label: impl Into<String>, target_id: impl Into<String>) -> Self {
        Self {
            kind: LinkKind::Relation,
            target_id: target_id.into(),
            label: Some(label.into()),
            weight: None,
        }
    }

    /// How much the edge is worth, from 0 to 1. The graph returns it on the edge.
    #[must_use]
    pub fn weight(mut self, weight: f64) -> Self {
        self.weight = Some(weight);
        self
    }
}
