use serde_json::json;

use super::*;

fn step(name: &str, arguments: Value, data: Value) -> (ToolCall, ToolResult) {
    let call = ToolCall {
        id: "1".into(),
        name: name.into(),
        arguments,
    };
    let result = ToolResult {
        call_id: "1".into(),
        outcome: Outcome::Success,
        content: String::new(),
        diff: None,
        data,
        attachments: Vec::new(),
    };
    (call, result)
}

/// A list with one task for each letter: done, now, or waiting.
fn list(states: &str) -> Todos {
    let items = states.chars().enumerate().map(|(n, state)| {
        let status = match state {
            'd' => "done",
            'n' => "in_progress",
            _ => "pending",
        };
        json!({"text": format!("task {n}"), "status": status})
    });
    let todos: Vec<Value> = items.collect();
    let mut list = Todos::default();
    let (call, result) = step("todo", json!({"todos": todos}), Value::Null);
    assert!(list.hear(&call, &result));
    list
}

fn rows(list: &Todos, wide: usize, most: usize) -> Vec<String> {
    list.rows(Paint::none(), wide, most, "ctrl-t")
}

#[test]
fn an_open_list_shows_what_is_done_what_is_being_done_and_what_remains() {
    let rows = rows(&list("dnw"), 80, 6);
    assert_eq!(rows.len(), 4);
    assert!(rows[0].contains("Tasks  1 of 3 done"), "{rows:#?}");
    assert_eq!(
        rows[1..],
        ["  [✓] task 0", "  [•] task 1", "  [ ] task 2"].map(String::from)
    );
}

#[test]
fn one_row_says_how_far_it_is_and_what_is_being_done() {
    assert_eq!(
        rows(&list("dnw"), 80, 1),
        ["  Tasks  1 of 3 done  [•] task 1   ctrl-t opens"]
    );
    assert_eq!(
        rows(&list("dww"), 40, 1),
        ["  Tasks  1 of 3 done  [ ] task 1"]
    );
}

#[test]
fn a_long_list_stays_around_the_task_that_is_being_done() {
    for (states, shown) in [
        (
            "nwwwwwww",
            ["task 0", "task 1", "task 2", "task 3", "and 4 more"],
        ),
        (
            "dddnwwww",
            ["task 2", "task 3", "task 4", "task 5", "and 2 more"],
        ),
        (
            "ddddddnw",
            ["task 3", "task 4", "task 5", "task 6", "task 7"],
        ),
    ] {
        let rows = rows(&list(states), 80, 6);
        let rows: Vec<&str> = rows[1..].iter().map(|row| row.trim()).collect();
        assert_eq!(rows.len(), shown.len(), "{states}: {rows:#?}");
        for (row, shown) in rows.iter().zip(shown) {
            assert!(row.ends_with(shown), "{states}: {rows:#?}");
        }
    }
}

#[test]
fn no_row_is_wider_than_the_window() {
    let mut list = Todos::default();
    let long = json!({"todos": [{"text": "a very long task ".repeat(9), "status": "in_progress"}]});
    let (call, result) = step("todo", long, Value::Null);
    list.hear(&call, &result);
    for wide in [1, 8, 20, 59, 60, 80] {
        for most in [1, 6] {
            let rows = rows(&list, wide, most);
            assert!(rows.iter().all(|row| text::width(row) <= wide), "{rows:#?}");
        }
    }
}

#[test]
fn it_opens_by_itself_only_while_there_is_work_on_it() {
    let mut list = list("dnw");
    assert_eq!(list.most(true, 30), MAX_ROWS);
    assert_eq!([list.most(false, 30), list.most(true, 12)], [1, 1]);
    list.begin();
    assert_eq!(list.most(true, 30), 1, "a turn about something else");
}

#[test]
fn what_the_user_opened_or_folded_stays_that_way() {
    let mut list = list("dnw");
    list.fold(true);
    assert_eq!(list.most(true, 30), 1);
    list.fold(false);
    assert_eq!([list.most(false, 30), list.most(true, 12)], [15, 6]);
}

#[test]
fn nothing_is_shown_once_everything_is_done() {
    let list = list("ddd");
    assert!(list.is_over() && rows(&list, 80, 6).is_empty());
    let lines = list.listed(Paint::none());
    assert_eq!(lines.len(), 4);
}

#[test]
fn the_same_list_again_is_nothing_new() {
    let mut list = Todos::default();
    let todos = json!({"todos": [{"text": "a", "status": "pending"}]});
    let (call, result) = step("todo", todos, Value::Null);
    assert!(list.hear(&call, &result));
    assert!(!list.hear(&call, &result));
}

#[test]
fn both_lists_of_claude_are_understood() {
    let todos = json!({"todos": [
        {"content": "Read it", "status": "completed", "activeForm": "Reading it"},
        {"content": "Fix it", "status": "in_progress", "activeForm": "Fixing it"},
    ]});
    let mut whole = Todos::default();
    let (call, result) = step("TodoWrite", todos, Value::Null);
    whole.hear(&call, &result);

    let mut single = Todos::default();
    for (name, arguments, data) in [
        (
            "TaskCreate",
            json!({"subject": "Read it"}),
            json!({"task": {"id": "1"}}),
        ),
        (
            "TaskCreate",
            json!({"subject": "Fix"}),
            json!({"task": {"id": "2"}}),
        ),
        (
            "TaskCreate",
            json!({"subject": "Drop it"}),
            json!({"task": {"id": "3"}}),
        ),
        (
            "TaskUpdate",
            json!({"taskId": "1", "status": "completed"}),
            Value::Null,
        ),
        (
            "TaskUpdate",
            json!({"task_id": 2, "status": "in_progress", "subject": "Fix it"}),
            Value::Null,
        ),
        (
            "TaskUpdate",
            json!({"id": "3", "status": "deleted"}),
            Value::Null,
        ),
    ] {
        let (call, result) = step(name, arguments, data);
        assert!(single.hear(&call, &result), "{name}");
    }
    assert_eq!(rows(&whole, 80, 6), rows(&single, 80, 6));
    let (call, result) = step(
        "TaskUpdate",
        json!({"taskId": "9", "status": "completed"}),
        Value::Null,
    );
    assert!(!single.hear(&call, &result), "a task from before this chat");
}

#[test]
fn the_text_of_a_task_cannot_draw_on_the_window() {
    let todos = json!({"todos": [{"text": "a\u{1b}[2Jb\nc\u{202e}", "status": "pending"}]});
    let mut list = Todos::default();
    let (call, result) = step("todo", todos, Value::Null);
    list.hear(&call, &result);
    assert_eq!(rows(&list, 80, 6)[1], "  [ ] ab c");
}

#[test]
fn an_earlier_chat_comes_back_with_the_tasks_that_remained() {
    let event = |kind: &str, payload: Value| Event {
        schema_version: 1,
        event_id: String::new(),
        session_id: String::new(),
        sequence: 0,
        recorded_at: chrono::Utc::now(),
        kind: kind.into(),
        payload,
    };
    let mut events = Vec::new();
    for (status, outcome) in [("in_progress", "success"), ("done", "error")] {
        let todos = json!({"todos": [{"text": "Fix it", "status": status}]});
        let call = json!({"id": status, "name": "todo", "arguments": todos});
        events.push(event(
            "assistant_message",
            json!({"text": "", "calls": [call]}),
        ));
        events.push(event("tool_call_emitted", call));
        let result = json!({"call_id": status, "outcome": outcome, "content": ""});
        events.push(event("tool_result_recorded", result));
    }
    let events: Vec<&Event> = events.iter().collect();
    let list = Todos::of(&events);
    assert!(rows(&list, 80, 1)[0].contains("0 of 1 done  [•] Fix it"));
    assert_eq!(list.most(true, 30), 1);
}
