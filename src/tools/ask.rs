//! One question to the user. The engine answers the call itself, because only it holds the line to the user.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{Subject, Tool, ToolCtx, ToolOutput};
use crate::protocol::ToolSpec;
use crate::workspace::Workspace;
use crate::{Error, Result};

pub const NAME: &str = "ask";

pub struct Ask;

/// The question and its suggested answers.
pub fn parse(args: &Value) -> Result<(String, Vec<String>)> {
    let question = args["question"]
        .as_str()
        .map(str::trim)
        .filter(|q| !q.is_empty());
    let question = question.ok_or_else(|| Error::tool("ask needs a `question`."))?;
    let options = args["options"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    Ok((
        question.into(),
        options
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
    ))
}

#[async_trait]
impl Tool for Ask {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Ask the user one question and wait for the answer. Only for a choice that is theirs to make and \
                that the code, the request and common sense cannot settle."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string"},
                    "options": {"type": "array", "items": {"type": "string"}, "description": "Suggested answers, best first"}
                },
                "required": ["question"]
            }),
        }
    }

    fn subjects(&self, args: &Value, _: &Workspace) -> Result<Vec<Subject>> {
        parse(args).map(|_| Vec::new())
    }

    async fn run(&self, _: Value, _: &ToolCtx) -> Result<ToolOutput> {
        Err(Error::tool("Nobody can be asked here."))
    }
}
