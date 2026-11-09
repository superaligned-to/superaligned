use memory_core::js_json::JsonValue;
use memory_service::buffer::Turn;
use memory_service::extraction::{
    ExtractionOutput, extraction_instruction, parse_extraction_output, transcript,
};
use memory_service::llm::{
    CompleteRequest, LlmClient, LlmError, Schema, Tier, system_message, user_message,
};

struct JsonSchema;

impl Schema for JsonSchema {
    fn parse(&self, value: &JsonValue) -> Result<JsonValue, String> {
        parse_extraction_output(value)
            .map(|output| output.to_json())
            .map_err(|issues| issues.message())
    }
}

pub async fn extract_json(
    client: &LlmClient,
    turns: &[Turn],
) -> Result<ExtractionOutput, LlmError> {
    if turns.is_empty() {
        return Ok(ExtractionOutput {
            facts: Vec::new(),
            corrections: Vec::new(),
        });
    }

    let request = CompleteRequest::new(
        Tier::Fast,
        vec![
            system_message(extraction_instruction()),
            user_message(transcript(turns)),
        ],
    );
    let value = client.parse_with_schema(&request, &JsonSchema).await?;

    parse_extraction_output(&value).map_err(|issues| LlmError::message(issues.message()))
}
