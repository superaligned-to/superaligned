use std::sync::Arc;

use memory_service::agent::extract::{NoLookup, ToolOptions, Vocab, extract_via_tools};
use memory_service::buffer::Turn;
use memory_service::extraction::ExtractionOutput;
use memory_service::llm::{LlmClient, LlmError};
use memory_service::profile::{DEFAULT_RESERVED, PRESETS, Vocabulary, resolve};

use super::arm::Scope;

pub fn vocabulary_for(scope: Scope) -> Result<Vocabulary, String> {
    if scope == Scope::Default {
        return Ok(Vocabulary::default());
    }

    let coding = resolve(&["coding".to_owned()], &DEFAULT_RESERVED, PRESETS, None)
        .map_err(|err| err.text().to_owned())?;

    Ok(match scope {
        Scope::Default => Vocabulary::default(),
        Scope::Instructions => Vocabulary {
            instructions: coding.instructions,
            ..Vocabulary::default()
        },
        Scope::Vocabulary => Vocabulary {
            instructions: coding.instructions,
            entity_types: coding.entity_types,
            categories: coding.categories,
            edge_types: Vec::new(),
        },
        Scope::Profile => coding,
    })
}

pub async fn extract_tools(
    client: &LlmClient,
    turns: &[Turn],
    vocabulary: &Vocabulary,
    timeout_ms: u64,
) -> Result<ExtractionOutput, LlmError> {
    let done = extract_via_tools(
        client,
        turns,
        ToolOptions {
            guidance: None,
            vocab: Arc::new(Vocab::new(vocabulary)),
            lookup: Arc::new(NoLookup),
            aliases: Vec::new(),
            batch: "bench".to_owned(),
            at: turns.last().map(|t| t.at.clone()).unwrap_or_default(),
            timeout_ms,
            limits: None,
        },
    )
    .await?;

    Ok(done.output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_scope_adds_nothing() {
        assert_eq!(vocabulary_for(Scope::Default), Ok(Vocabulary::default()));
    }

    #[test]
    fn each_scope_adds_a_larger_part_of_the_coding_preset() {
        let ins = vocabulary_for(Scope::Instructions).unwrap_or_default();
        let voc = vocabulary_for(Scope::Vocabulary).unwrap_or_default();
        let all = vocabulary_for(Scope::Profile).unwrap_or_default();

        assert!(ins.instructions.extract.is_some());
        assert!(ins.entity_types.is_empty() && ins.categories.is_empty());
        assert!(!voc.entity_types.is_empty() && !voc.categories.is_empty());
        assert!(voc.edge_types.is_empty());
        assert!(!all.edge_types.is_empty());
        assert_eq!(all.entity_types, voc.entity_types);
    }
}
