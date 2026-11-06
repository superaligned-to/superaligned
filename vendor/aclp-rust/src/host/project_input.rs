use crate::protocol::{Input, InputField, NegotiatedConnection};

pub(crate) fn project_input(input: &Input, conn: &NegotiatedConnection) -> Input {
    let keep = |field: InputField| conn.grants.input_fields.contains(&field);
    Input {
        current_task: input
            .current_task
            .clone()
            .filter(|_| keep(InputField::CurrentTask)),
        message_text: input
            .message_text
            .clone()
            .filter(|_| keep(InputField::MessageText)),
        tool_name: input
            .tool_name
            .clone()
            .filter(|_| keep(InputField::ToolName)),
        tool_arguments: input
            .tool_arguments
            .clone()
            .filter(|_| keep(InputField::ToolArguments)),
        tool_result: input
            .tool_result
            .clone()
            .filter(|_| keep(InputField::ToolResult)),
        tool_call_ids: input
            .tool_call_ids
            .clone()
            .filter(|_| keep(InputField::ToolCallIds)),
        compaction_summary: input
            .compaction_summary
            .clone()
            .filter(|_| keep(InputField::CompactionSummary)),
    }
}
