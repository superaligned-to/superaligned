use bfm_core::log;
use std::path::Path;

use bfm_core::access::AccessContext;
use bfm_core::js_json::JsonValue;
use bfm_core::types::{MemoryFile, MemoryWrite};
use bfm_store::port::{StorageLike, StoreError};

use crate::costs::with_cost_stage;
use crate::embeddings::EmbedOpts;
use crate::fault::Fault;
use crate::vector_store::vector_store_for;

use super::{MemoryService, assert_safe_id};

#[derive(Clone, Debug, PartialEq)]
pub struct FrontmatterPatch {
    pub set: Vec<(String, JsonValue)>,
    pub clear: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransferRequest {
    pub id: String,
    pub source_namespace: String,
    pub frontmatter_patch: Option<FrontmatterPatch>,
}

fn apply_frontmatter_patch(
    source: &MemoryFile,
    patch: Option<&FrontmatterPatch>,
    destination_namespace: &str,
) -> MemoryWrite {
    let id = source.frontmatter.id().unwrap_or_default().to_owned();
    let mut frontmatter = source.frontmatter.clone();
    if let Some(patch) = patch {
        for key in &patch.clear {
            if key != "id" && key != "namespace" {
                frontmatter.remove(key);
            }
        }
        for (key, value) in &patch.set {
            if key != "id" && key != "namespace" {
                frontmatter.set(key.clone(), value.clone());
            }
        }
    }
    frontmatter.set("id", id);
    frontmatter.set("namespace", destination_namespace.to_owned());
    MemoryWrite {
        frontmatter,
        content: source.content.clone(),
    }
}

fn move_matches(file: &MemoryFile, id: &str, namespace: &str) -> bool {
    file.frontmatter.id() == Some(id)
        && file
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            == Some(namespace)
}

async fn fallback_move<S: StorageLike>(
    storage: &S,
    source: &MemoryFile,
    id: &str,
    source_namespace: &str,
    destination_namespace: &str,
    write: MemoryWrite,
) -> Result<MemoryFile, StoreError> {
    let id_lock = [id.to_owned()];
    storage
        .with_memory_locks(&id_lock, move || {
            Box::pin(async move {
                let current = storage
                    .get_memory_for_update(id, Some(source_namespace))
                    .await?
                    .ok_or_else(|| {
                        StoreError::message("Memory changed before transfer; retry the request")
                    })?;
                if !current.frontmatter.same_ignoring_use(&source.frontmatter)
                    || current.content != source.content
                {
                    return Err(StoreError::message(
                        "Memory changed before transfer; retry the request",
                    ));
                }
                if storage
                    .get_memory_by_id(id, Some(destination_namespace))
                    .await?
                    .is_some()
                {
                    return Err(StoreError::message(
                        "Memory already exists in the destination namespace",
                    ));
                }
                let locator = storage.write_memory(write).await?;
                let moved = match storage.read_memory_by_locator(&locator).await {
                    Ok(Some(moved)) => moved,
                    Ok(None) => {
                        let _ = storage.remove_memory_file(&locator).await;
                        return Err(StoreError::message("Transferred memory could not be read"));
                    }
                    Err(error) => {
                        let _ = storage.remove_memory_file(&locator).await;
                        return Err(error);
                    }
                };
                if !move_matches(&moved, id, destination_namespace) {
                    let _ = storage.remove_memory_file(Path::new(&moved.locator)).await;
                    return Err(StoreError::message(
                        "Storage returned an inconsistent memory move",
                    ));
                }
                if let Err(error) = storage
                    .remove_memory_file(Path::new(&current.locator))
                    .await
                {
                    let _ = storage.remove_memory_file(Path::new(&moved.locator)).await;
                    return Err(error);
                }
                Ok(moved)
            })
        })
        .await
}

async fn relocate_vectors(
    data_dir: &Path,
    embeddings: Option<&dyn crate::embeddings::Embeddings>,
    moved: &MemoryFile,
    source_namespace: &str,
) {
    let Some(embeddings) = embeddings else {
        return;
    };
    let id = moved.frontmatter.id().unwrap_or_default();
    let result: Result<(), String> = async {
        let space = embeddings.space().map_err(|error| error.to_string())?;
        let destination = vector_store_for(
            data_dir,
            moved
                .frontmatter
                .get("namespace")
                .and_then(JsonValue::as_str)
                .unwrap_or_default(),
            &space,
        );
        let source = vector_store_for(data_dir, source_namespace, &space);
        let input = [(id.to_owned(), moved.content.clone())];
        if destination.vectors_for(&input).await.contains_key(id) {
            source.forget(id).await;
            return Ok(());
        }

        destination.forget(id).await;
        let mut source_vectors = source.vectors_for(&input).await;
        let vector = match source_vectors.remove(id) {
            Some(vector) => vector,
            None => {
                let texts = [moved.content.clone()];
                with_cost_stage(
                    "embed: transfer",
                    embeddings.embed(&texts, EmbedOpts::default()),
                )
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .next()
                .ok_or_else(|| "transfer embedding returned no vector".to_owned())?
            }
        };
        destination
            .upsert(&[(id.to_owned(), moved.content.clone(), vector)])
            .await
            .map_err(|error| error.message)?;
        source.forget(id).await;
        Ok(())
    }
    .await;
    if let Err(reason) = result {
        log::warn(
            "service",
            "vector transfer skipped",
            &[
                ("id", JsonValue::String(id.to_string())),
                ("reason", JsonValue::String(reason.to_string())),
            ],
        );
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn transfer(
        &self,
        context: &AccessContext<'_>,
        request: &TransferRequest,
    ) -> Result<MemoryFile, Fault> {
        let id = assert_safe_id(&JsonValue::String(request.id.clone()))?;
        if !context.can_read(&request.source_namespace) {
            return Err(Fault::not_found(format!("no such memory: {id}")));
        }

        let source = self
            .storage
            .get_memory_for_update(&id, Some(&request.source_namespace))
            .await?
            .filter(|file| move_matches(file, &id, &request.source_namespace))
            .ok_or_else(|| Fault::not_found(format!("no such memory: {id}")))?;
        let destination_namespace = context.write_namespace;
        if request.source_namespace == destination_namespace && request.frontmatter_patch.is_none()
        {
            return Ok(source);
        }
        if request.source_namespace == destination_namespace {
            return Err(Fault::bad_request(
                "source and destination namespaces must differ for a transfer",
            ));
        }

        let write = apply_frontmatter_patch(
            &source,
            request.frontmatter_patch.as_ref(),
            destination_namespace,
        );
        let moved = match self.storage.move_memory(&source, write.clone()).await? {
            Some(moved) => moved,
            None => {
                fallback_move(
                    &*self.storage,
                    &source,
                    &id,
                    &request.source_namespace,
                    destination_namespace,
                    write,
                )
                .await?
            }
        };
        if !move_matches(&moved, &id, destination_namespace) {
            return Err(Fault::internal(
                "storage returned an inconsistent memory move",
            ));
        }
        relocate_vectors(
            &self.data_dir,
            self.embeddings.as_deref(),
            &moved,
            &request.source_namespace,
        )
        .await;
        self.reindex(&request.source_namespace).await;
        self.reindex(destination_namespace).await;
        Ok(moved)
    }
}
