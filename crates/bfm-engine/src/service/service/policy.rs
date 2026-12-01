use std::sync::Arc;

use crate::core::vocab::Vocabulary;

#[derive(Clone, Debug)]
pub struct WritePolicy {
    pub vocab: Arc<Vocabulary>,
}
