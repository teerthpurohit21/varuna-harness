//! What the model writes, formatted by a program of the user.

use serde_json::json;

use crate::harness::{Model, Place, call, read, said};

/// Only a shell is needed for it.
const SETTINGS: &str = r#"mode = "accept-edits"
[format.programs.loud]
command = ["sh", "-c", "read line < \"$0\"; echo \"$line!\" > \"$0\"", "$FILE"]
extensions = [".txt"]
"#;

#[test]
fn a_formatter_runs_after_an_edit_and_only_in_a_folder_that_is_trusted() {
    for (is_trusted, expected) in [(false, "hello\n"), (true, "hello!\n")] {
        let mut place = Place::new();
        if is_trusted {
            place = place.trusted();
        }
        place.config(SETTINGS);
        let model = Model::saying(vec![
            call("write", json!({"path": "a.txt", "content": "hello\n"})),
            json!({"content": "Done."}),
        ]);
        let out = model.run(&place, &[]).output().unwrap();
        let seen = said(&out.stdout) + &said(&out.stderr);
        assert_eq!(read(&place.project().join("a.txt")), expected, "{seen}");
        // The last one has the result of the call.
        let told = &said(&model.requests().last().unwrap().body);
        assert_eq!(
            told.contains("loud then formatted it"),
            is_trusted,
            "{told}"
        );
    }
}

#[test]
fn a_formatter_that_nobody_knows_is_named_at_the_start() {
    let place = Place::new().trusted();
    place.config("[format.programs.odd]\n");
    let model = Model::saying(vec![json!({"content": "Done."})]);
    let out = model.run(&place, &[]).output().unwrap();
    let seen = said(&out.stdout) + &said(&out.stderr);
    assert!(seen.contains("format.programs.odd"), "{seen}");
    assert!(!out.status.success());
    assert!(model.requests().is_empty());
}
