pub(crate) mod ctxpack;
pub mod entity_recall;
pub mod recall;
pub mod recall_budget;
pub mod recall_sections;
pub mod service;

#[cfg(test)]
pub(crate) static FIXTURE: std::sync::LazyLock<crate::core::vocab::Vocabulary> =
    std::sync::LazyLock::new(|| crate::service::ontology::default_ontology().vocab.clone());
