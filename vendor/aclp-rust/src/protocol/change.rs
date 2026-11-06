use serde::{Deserialize, Serialize};

use super::primitives::Id;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeParams {
    pub connection_id: Id,
    pub change_id: Id,
    pub session_id: Id,
    pub invalidated: Vec<Id>,
}
