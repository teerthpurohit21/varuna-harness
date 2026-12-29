//! Tolerant readers for each CLI's NDJSON. Unknown events and fields are ignored.

use serde_json::{Value, json};

use crate::process::clip;
use crate::protocol::{LiveEvent, LiveSink, Outcome, ToolCall, ToolResult, Usage};
use crate::tools::{MAX_OUTPUT_BYTES, cut_middle};

const MAX_SUMMARY: usize = 32 << 10;
pub(super) const MAX_REASON: usize = 8 << 10;

#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub summary: String,
    pub session: Option<String>,
    pub usage: Option<Usage>,
    pub error: Option<String>,
    pub auth_failed: bool,
    /// The event that ends a run has come. Without it the run was cut off.
    pub finished: bool,
    /// The user stopped it.
    pub cancelled: bool,
    /// The vendor does not have the conversation that was to go on.
    pub lost: bool,
    /// The model of the last request and how many tokens it carried.
    pub(super) carried: Option<(String, u64)>,
    /// How often the agent has said that it waits for its provider, since the last sign of life.
    pub waits: u32,
    /// What was refused during the run: the command, the file, or else the name of the tool.
    pub denied: Vec<String>,
}

impl Parsed {
    pub(super) fn set_summary(&mut self, text: &str) {
        self.summary = clip(text, MAX_SUMMARY);
    }

    pub(super) fn set_usage(&mut self, usage: Usage, live: &LiveSink) {
        self.usage = Some(usage);
        live.send(LiveEvent::Usage {
            usage,
            cost_usd: None,
        });
    }
}

/// Claude tells the size of a request with each message, and the room its model has only at the end.
fn claude_context(carried: Option<&(String, u64)>, models: &Value) -> Option<LiveEvent> {
    let (model, used) = carried?;
    // The key can say more than the message does, such as the longer window.
    let mut models = models.as_object()?.iter();
    let (_, about) = models.find(|(name, _)| name.starts_with(model))?;
    let window = about["contextWindow"].as_u64().filter(|size| *size > 0)?;
    Some(LiveEvent::Context {
        used: *used,
        window,
    })
}

fn claude_usage(usage: &Value) -> Usage {
    Usage {
        input_tokens: count(usage, "input_tokens"),
        output_tokens: count(usage, "output_tokens"),
        cache_read_tokens: count(usage, "cache_read_input_tokens"),
        cache_write_tokens: count(usage, "cache_creation_input_tokens"),
    }
}

/// The agent asks its provider again by itself. `seconds` is 0 when it does not say when.
pub(super) fn waiting(parsed: &mut Parsed, live: &LiveSink, reason: &str, seconds: u64) {
    parsed.waits += 1;
    live.send(LiveEvent::Waiting {
        reason: clip(reason, MAX_REASON),
        seconds,
        attempt: parsed.waits,
    });
}

pub(super) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub(super) fn count(value: &Value, key: &str) -> u64 {
    value[key].as_u64().unwrap_or_default()
}

fn names(list: &Value, key: &str) -> Vec<String> {
    let items = list.as_array().into_iter().flatten();
    items.map(|item| text(item, key).to_owned()).collect()
}

/// Antigravity's own names for the two things everybody wants to see: which file and which command.
fn renamed(parameters: &Value) -> Value {
    let Value::Object(fields) = parameters else {
        return parameters.clone();
    };
    let rename = |key: &String| match key.as_str() {
        "Path" | "AbsolutePath" | "TargetFile" | "DirectoryPath" | "SearchPath" => "path".into(),
        "CommandLine" => "command".into(),
        "Query" | "Pattern" => "query".into(),
        _ => key.clone(),
    };
    fields
        .iter()
        .map(|(key, value)| (rename(key), value.clone()))
        .collect()
}

pub(super) fn start(live: &LiveSink, id: &str, name: &str, arguments: Value) {
    let call = ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    };
    live.send(LiveEvent::ToolStart { call });
}

/// The change as Claude reports it beside a tool's result: hunks for an edit, all of a new file.
fn claude_diff(report: &Value) -> Option<String> {
    let file = text(report, "filePath");
    let mut lines = Vec::new();
    for hunk in report["structuredPatch"].as_array()? {
        lines.push(format!(
            "@@ -{},{} +{},{} @@",
            hunk["oldStart"], hunk["oldLines"], hunk["newStart"], hunk["newLines"]
        ));
        let changed = hunk["lines"].as_array().into_iter().flatten();
        lines.extend(changed.filter_map(|line| Some(line.as_str()?.to_owned())));
    }
    let content = text(report, "content");
    if lines.is_empty() && report["type"] == "create" && !content.is_empty() {
        lines.push(format!("@@ -0,0 +1,{} @@", content.lines().count()));
        lines.extend(content.lines().map(|line| format!("+{line}")));
    }
    let head = format!("--- a/{file}\n+++ b/{file}\n");
    (!lines.is_empty()).then(|| clipped_diff(head + &lines.join("\n")))
}

/// These are shown and saved like those of our own tools, so the same limits hold.
pub(super) fn clipped_diff(diff: String) -> String {
    cut_middle(diff, MAX_OUTPUT_BYTES)
}

pub(super) fn clipped(output: &str) -> String {
    let note = "\n[cut; `varuna trace` has all of it]";
    if output.len() <= MAX_OUTPUT_BYTES {
        return output.into();
    }
    cut_middle(output.into(), MAX_OUTPUT_BYTES - note.len()) + note
}

fn end(live: &LiveSink, id: &str, failed: bool, content: &str) {
    let result = result(id, failed, content);
    live.send(LiveEvent::ToolEnd { result });
}

fn result(id: &str, failed: bool, content: &str) -> ToolResult {
    ToolResult {
        call_id: id.into(),
        outcome: if failed {
            Outcome::Error
        } else {
            Outcome::Success
        },
        content: clipped(content),
        diff: None,
        data: Value::Null,
        attachments: Vec::new(),
    }
}

pub(super) fn claude(event: &Value, parsed: &mut Parsed, live: &LiveSink) {
    if let Some(id) = event["session_id"].as_str() {
        parsed.session = Some(id.into());
    }
    let kind = text(event, "type");
    // It writes that it gave up in the form of an answer.
    if ["stream_event", "assistant", "user"].contains(&kind)
        && event["is_api_error_message"] != true
    {
        parsed.waits = 0;
    }
    match kind {
        "system" if text(event, "subtype") == "api_retry" => {
            let reason = match event["error_status"].as_u64() {
                Some(status) => {
                    let error = text(event, "error").replace('_', " ");
                    format!("claude was told: {error} (HTTP {status})")
                }
                None => "claude gets no answer from its service".into(),
            };
            let pause = count(event, "retry_delay_ms").div_ceil(1_000);
            waiting(parsed, live, &reason, pause);
        }
        "stream_event" => {
            let delta = &event["event"]["delta"];
            match text(delta, "type") {
                "text_delta" => live.send(LiveEvent::Text {
                    text: text(delta, "text").into(),
                }),
                "thinking_delta" if !text(delta, "thinking").is_empty() => {
                    live.send(LiveEvent::Thinking {
                        text: text(delta, "thinking").into(),
                    });
                }
                _ => {}
            }
        }
        // Tool input arrives whole here; the stream deltas only carry fragments of it.
        "assistant" | "user" => {
            let message = &event["message"];
            // Its own helpers have conversations of their own.
            if message["usage"].is_object() && event["parent_tool_use_id"].is_null() {
                let usage = claude_usage(&message["usage"]);
                let used = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
                parsed.carried = Some((text(message, "model").into(), used));
            }
            for block in message["content"].as_array().into_iter().flatten() {
                match text(block, "type") {
                    "tool_use" => start(
                        live,
                        text(block, "id"),
                        text(block, "name"),
                        block["input"].clone(),
                    ),
                    "tool_result" => {
                        let content = match &block["content"] {
                            Value::String(s) => s.clone(),
                            Value::Array(parts) => {
                                parts.iter().filter_map(|p| p["text"].as_str()).collect()
                            }
                            _ => String::new(),
                        };
                        let failed = block["is_error"].as_bool() == Some(true);
                        let mut result = result(text(block, "tool_use_id"), failed, &content);
                        let report = &event["tool_use_result"];
                        result.diff = claude_diff(report);
                        // What later changes of a new task call it.
                        if let Some(id) = report["task"]["id"].as_str() {
                            result.data = json!({"task": {"id": id}});
                        }
                        live.send(LiveEvent::ToolEnd { result });
                    }
                    _ => {}
                }
            }
        }
        "result" => {
            parsed.finished = true;
            let denials = event["permission_denials"].as_array();
            let what = |denial: &Value| {
                let input = &denial["tool_input"];
                let mut told = ["command", "file_path", "url"]
                    .map(|key| text(input, key))
                    .into_iter();
                let what = told.find(|what| !what.is_empty());
                what.unwrap_or_else(|| text(denial, "tool_name")).to_owned()
            };
            parsed.denied = denials.into_iter().flatten().map(what).collect();
            let errors = event["errors"].as_array().into_iter().flatten();
            let errors: Vec<&str> = errors.filter_map(Value::as_str).collect();
            let message = match text(event, "result") {
                "" => &errors.join("\n"),
                message => message,
            };
            parsed.set_summary(message);
            if event["is_error"].as_bool() == Some(true)
                || text(event, "subtype").starts_with("error")
            {
                let why = if message.is_empty() {
                    text(event, "subtype")
                } else {
                    message
                };
                parsed.error = Some(clip(why, MAX_REASON));
                parsed.auth_failed = event["api_error_status"].as_u64() == Some(401);
            }
            let usage = &event["usage"];
            if usage.is_object() {
                parsed.set_usage(claude_usage(usage), live);
            }
            if let Some(context) = claude_context(parsed.carried.as_ref(), &event["modelUsage"]) {
                live.send(context);
            }
        }
        _ => {}
    }
}

pub(super) fn codex(event: &Value, parsed: &mut Parsed, live: &LiveSink) {
    let item = &event["item"];
    let id = text(item, "id");
    // An item can also be a warning about the connection.
    if item.is_object() && item["type"] != "error" {
        parsed.waits = 0;
    }
    match (text(event, "type"), text(item, "type")) {
        ("thread.started", _) => parsed.session = event["thread_id"].as_str().map(Into::into),
        ("item.started", "command_execution") => {
            start(live, id, "bash", json!({ "command": item["command"] }));
        }
        ("item.started", "mcp_tool_call") => {
            start(live, id, text(item, "tool"), item["arguments"].clone())
        }
        ("item.completed", "command_execution") => {
            let failed = item["exit_code"].as_i64().is_some_and(|code| code != 0);
            end(live, id, failed, text(item, "aggregated_output"));
        }
        ("item.completed", "mcp_tool_call") => {
            end(
                live,
                id,
                text(item, "status") == "failed",
                &item["result"].to_string(),
            );
        }
        ("item.completed", "file_change") => {
            let changes = item["changes"].as_array().into_iter().flatten();
            for (n, change) in changes.enumerate() {
                let id = format!("{id}_{n}");
                start(live, &id, "edit", change.clone());
                end(live, &id, text(item, "status") == "failed", "");
            }
        }
        // The whole list each time. It does not say which one is being done.
        ("item.started" | "item.updated" | "item.completed", "todo_list") => {
            let items = item["items"].as_array().into_iter().flatten();
            let todos = items.map(|item| {
                let is_done = item["completed"].as_bool() == Some(true);
                json!({"text": item["text"], "status": if is_done { "done" } else { "pending" }})
            });
            start(
                live,
                id,
                "todo",
                json!({"todos": todos.collect::<Vec<_>>()}),
            );
            end(live, id, false, "");
        }
        ("item.completed", "agent_message") => {
            parsed.set_summary(text(item, "text"));
            // Each message and each thought is whole, and the next one starts a new paragraph.
            live.send(LiveEvent::Text {
                text: format!("{}\n\n", text(item, "text")),
            });
        }
        ("item.completed", "reasoning") => {
            live.send(LiveEvent::Thinking {
                text: format!("{}\n", text(item, "text")),
            });
        }
        ("turn.completed", _) => {
            parsed.finished = true;
            // A transient "error" event is not fatal when the turn then completes.
            parsed.error = None;
            let usage = &event["usage"];
            let cached = count(usage, "cached_input_tokens");
            parsed.set_usage(
                Usage {
                    input_tokens: count(usage, "input_tokens").saturating_sub(cached),
                    output_tokens: count(usage, "output_tokens"),
                    cache_read_tokens: cached,
                    cache_write_tokens: count(usage, "cache_write_input_tokens"),
                },
                live,
            );
        }
        ("turn.failed", _) => {
            parsed.error = Some(clip(text(&event["error"], "message"), MAX_REASON))
        }
        ("error", _) => {
            let message = text(event, "message");
            parsed.error = Some(clip(message, MAX_REASON));
            // "Reconnecting... 2/5 (why)", and "Reconnecting... waiting for network (why)".
            if let Some(what) = message.strip_prefix("Reconnecting... ") {
                let why = what.split_once('(').map_or(what, |(_, why)| why);
                let why = why.strip_suffix(')').unwrap_or(why);
                waiting(parsed, live, &format!("codex: {why}"), 0);
            }
        }
        _ => {}
    }
}

pub(super) fn agy(event: &Value, parsed: &mut Parsed, live: &LiveSink) {
    match text(event, "event") {
        "init" => parsed.session = event["conversation_id"].as_str().map(Into::into),
        "step_update" => {
            let step = &event["step_update"];
            if let Some(delta) = step["text_delta"].as_str() {
                live.send(LiveEvent::Text { text: delta.into() });
                // Kept in case the result carries no response text.
                if parsed.summary.len() < MAX_SUMMARY {
                    parsed.summary.push_str(delta);
                }
            }
            if text(step, "step_type") == "tool" {
                let id = format!("step_{}", count(step, "step_index"));
                match text(step, "state") {
                    "ACTIVE" => start(
                        live,
                        &id,
                        text(step, "tool_name"),
                        renamed(&step["tool_info"]["parameters"]),
                    ),
                    "DONE" => end(live, &id, false, ""),
                    _ => {
                        let error = &step["tool_info"]["error"];
                        end(live, &id, true, text(error, "message"));
                    }
                }
            }
        }
        "result" => {
            parsed.finished = true;
            let result = &event["result"];
            parsed.denied = names(&result["denied_actions"], "display_name");
            // Text before a refusal is not an answer.
            if !text(result, "response").is_empty() || !parsed.denied.is_empty() {
                parsed.set_summary(text(result, "response"));
            }
            if text(result, "status") != "SUCCESS" {
                let why = [
                    text(result, "error"),
                    text(result, "response"),
                    text(result, "status"),
                ]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("agy reported a failure");
                parsed.error = Some(clip(why, MAX_REASON));
            }
            let usage = &result["usage"];
            if usage.is_object() {
                parsed.set_usage(
                    Usage {
                        input_tokens: count(usage, "input_tokens"),
                        output_tokens: count(usage, "output_tokens"),
                        cache_read_tokens: count(usage, "cache_read_tokens"),
                        cache_write_tokens: 0,
                    },
                    live,
                );
            }
        }
        _ => {}
    }
}
