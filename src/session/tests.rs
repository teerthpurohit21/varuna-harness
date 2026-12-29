use super::*;

fn store(dir: &tempfile::TempDir, secrets: &[&str]) -> SessionStore {
    SessionStore::new(
        dir.path().join("state"),
        secrets.iter().map(|s| s.to_string()).collect(),
    )
}

fn call(id: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "bash".into(),
        arguments: json!({"command": "echo"}),
    }
}

fn result(id: &str, outcome: Outcome, content: &str) -> ToolResult {
    ToolResult {
        call_id: id.into(),
        outcome,
        content: content.into(),
        diff: None,
        data: Value::Null,
        attachments: Vec::new(),
    }
}

fn cost(amount: Option<&str>) -> CostRecord {
    CostRecord {
        backend: "x/y".into(),
        usage: Usage {
            input_tokens: 1,
            output_tokens: 2,
            cache_read_tokens: 3,
            cache_write_tokens: 4,
        },
        latency_ms: 5,
        cost_usd: amount.map(str::to_owned),
        billing: "metered".into(),
        purpose: None,
    }
}

fn new_session(store: &SessionStore) -> (String, PathBuf) {
    let session = store.create().unwrap();
    (session.id().to_owned(), session.path().to_owned())
}

fn files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .flat_map(|p| if p.is_dir() { files(&p) } else { vec![p] })
        .collect()
}

#[test]
fn survives_restart_with_one_writer() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let mut session = store.create().unwrap();
    let id = session.id().to_owned();
    session
        .append("user_message", json!({"text": "fix  the\nbug"}))
        .unwrap();
    assert!(matches!(store.resume(&id), Err(Error::SessionBusy(_))));
    assert_eq!(store.read(&id).unwrap(), session.events());
    drop(session);

    let session = store.resume(&id).unwrap();
    let kinds: Vec<_> = session
        .events()
        .iter()
        .map(|e| (e.sequence, e.kind.as_str()))
        .collect();
    assert_eq!(kinds, [(1, STARTED), (2, "user_message")]);
    fn send<T: Send>(_: &T) {}
    send(&session);
}

#[test]
fn ledger_closes_every_call_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &["hunter2-secret"]);
    let mut session = store.create().unwrap();
    let id = session.id().to_owned();
    session.emit_call(&call("a")).unwrap();
    session.emit_call(&call("b")).unwrap();
    assert!(matches!(
        session.emit_call(&call("a")),
        Err(Error::Ledger(_))
    ));
    assert!(
        session
            .record_result(&result("ghost", Outcome::Success, ""))
            .is_err()
    );
    let done = result("a", Outcome::Success, "hunter2-secret");
    session.record_result(&done).unwrap();
    session.record_result(&done).unwrap();
    assert!(
        session
            .record_result(&result("a", Outcome::Error, ""))
            .is_err()
    );
    assert_eq!(session.pending_calls(), ["b"]);
    drop(session);

    drop(store.resume(&id).unwrap());
    let mut session = store.resume(&id).unwrap();
    assert!(session.pending_calls().is_empty());
    let results: Vec<_> = session.payloads(RESULT).collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[1]["outcome"], "interrupted");
    session.record_result(&done).unwrap();
}

#[test]
fn costs_are_exact_and_unknown_is_not_zero() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = store(&dir, &[]).create().unwrap();
    assert_eq!(session.total_cost_usd(), "0");
    for amount in [Some("0.1"), Some("0.2"), None, Some("0.000000001")] {
        session.record_cost(&cost(amount)).unwrap();
    }
    for bad in ["NaN", "Infinity", "-1", "abc", ""] {
        assert!(session.record_cost(&cost(Some(bad))).is_err(), "{bad}");
    }
    assert_eq!(session.total_cost_usd(), "0.300000001");
    let stored: CostRecord =
        serde_json::from_value(session.events().last().unwrap().payload.clone()).unwrap();
    assert_eq!(
        stored,
        cost(Some("0.000000001")),
        "usage counts must not be redacted"
    );
    assert!(session.events()[3].payload["cost_usd"].is_null());
}

#[test]
fn only_an_incomplete_tail_is_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let (id, path) = new_session(&store);
    let valid = fs::read(&path).unwrap();
    fs::write(&path, [valid.as_slice(), b"{\"incomplete\":"].concat()).unwrap();
    assert!(matches!(store.read(&id), Err(Error::SessionCorrupt(_))));

    let session = store.resume(&id).unwrap();
    assert_eq!(session.events().last().unwrap().kind, RECOVERED);
    assert!(fs::read(&path).unwrap().starts_with(&valid));
    let kept = files(&dir.path().join("state/recovery"));
    assert_eq!(fs::read(&kept[0]).unwrap(), b"{\"incomplete\":");
    assert_eq!(store.read(&id).unwrap().len(), 2);
}

#[test]
fn damage_fails_loudly_and_leaves_the_file_and_lock_alone() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let mut session = store.create().unwrap();
    session.append("step_started", json!({})).unwrap();
    let (id, path) = (session.id().to_owned(), session.path().to_owned());
    drop(session);
    let good = fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = good.lines().collect();
    for bad in [
        format!("{}\nnot-json\n{}\n", lines[0], lines[1]),
        format!("{}\n", lines[1]),
        format!("{}\n{}\n", lines[0], lines[0]),
        good.replace(&id, "someone-else"),
        good.replace("\"schema_version\":1", "\"schema_version\":2"),
        format!("{}\nnot-json\n{{\"half", lines[0]),
        String::new(),
    ] {
        fs::write(&path, &bad).unwrap();
        assert!(
            matches!(store.resume(&id), Err(Error::SessionCorrupt(_))),
            "{bad}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
    fs::write(&path, good).unwrap();
    store.resume(&id).unwrap();
}

#[test]
fn a_complete_last_event_only_lacks_its_newline() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let mut session = store.create().unwrap();
    session.append("step_started", json!({})).unwrap();
    let (id, path) = (session.id().to_owned(), session.path().to_owned());
    drop(session);
    let good = fs::read_to_string(&path).unwrap();
    for lines in [1, 2] {
        let text: String = good.split_inclusive('\n').take(lines).collect();
        fs::write(&path, text.trim_end()).unwrap();
        let mut session = store.resume(&id).unwrap();
        assert_eq!(session.events().len(), lines, "nothing was cut or added");
        session.append("next", json!({})).unwrap();
        drop(session);
        assert_eq!(store.read(&id).unwrap().len(), lines + 1);
        assert!(!dir.path().join("state/recovery").exists());
    }
}

#[test]
fn a_damaged_middle_line_is_named_with_a_way_out() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let mut session = store.create().unwrap();
    for _ in 0..2 {
        session.append("step_started", json!({})).unwrap();
    }
    let (id, path) = (session.id().to_owned(), session.path().to_owned());
    drop(session);
    let good = fs::read_to_string(&path).unwrap();
    let mut lines: Vec<&str> = good.lines().collect();
    lines[1] = "private-damage";
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    for error in [store.resume(&id).unwrap_err(), store.read(&id).unwrap_err()] {
        let text = error.to_string();
        assert!(text.contains("line 2") && text.contains("delete"), "{text}");
        assert!(text.contains(&path.display().to_string()), "{text}");
        assert!(!text.contains("private-damage"), "{text}");
    }
    // The advice works.
    fs::write(&path, format!("{}\n", lines[0])).unwrap();
    assert_eq!(store.resume(&id).unwrap().events().len(), 1);
}

#[test]
fn unreadable_sessions_are_listed_last() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let (good, _) = new_session(&store);
    let (bad, path) = new_session(&store);
    fs::write(&path, "junk\n").unwrap();
    for _ in 0..2 {
        let all = store.list().unwrap();
        let seen: Vec<_> = all.iter().map(|s| (&s.id, s.unreadable)).collect();
        assert_eq!(seen, [(&good, false), (&bad, true)]);
    }
}

#[test]
fn a_session_may_have_come_with_the_project_when_git_cannot_tell() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join(".varuna"), Vec::new());
    let mut session = store.create().unwrap();
    let words = json!({"text": "hello"});
    let said = session.append("user_message", words.clone()).unwrap();
    let id = session.id().to_owned();
    drop(session);
    let ours = store.resume(&id).unwrap();
    assert!(ours.is_ours(&said) && store.latest().unwrap().id == id);
    drop(ours);

    fs::write(dir.path().join(".git"), "nonsense").unwrap();
    assert!(matches!(store.origin(&id), Origin::Unknown(_)));
    let told = store.latest().unwrap_err().to_string();
    assert!(told.contains("could not tell"), "{told}");
    let mut session = store.resume(&id).unwrap();
    assert!(!session.is_ours(&said));
    let new = session.append("user_message", words).unwrap();
    assert!(session.is_ours(&new), "it was said here");
}

#[test]
fn a_session_that_is_a_link_is_listed_without_reading_it() {
    if !crate::workspace::can_link() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let theirs = SessionStore::new(dir.path().join("theirs"), Vec::new());
    let (id, path) = new_session(&theirs);
    let state = dir.path().join("project").join(crate::workspace::STATE_DIR);
    let link = state.join("sessions").join(format!("{id}.jsonl"));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    crate::workspace::symlink(&path, &link).unwrap();
    let all = SessionStore::new(state, Vec::new()).list().unwrap();
    assert!(all.len() == 1 && all[0].unreadable, "{all:?}");
}

#[test]
fn a_forked_copy_of_the_lock_does_not_outlive_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let session = store.create().unwrap();
    let id = session.id().to_owned();
    // What a child holds between fork and exec.
    let _copy = session._lock.0.try_clone().unwrap();
    drop(session);
    store.resume(&id).unwrap();
}

#[test]
fn ids_cannot_escape_and_missing_sessions_leave_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    for id in ["../outside", "", "a/b", "nope"] {
        assert!(matches!(store.resume(id), Err(Error::Other(_))), "{id}");
        assert!(store.read(id).is_err());
    }
    assert!(store.list().unwrap().is_empty());
    assert!(!dir.path().join("state").exists());
}

#[test]
fn secrets_never_reach_any_file() {
    let dir = tempfile::tempdir().unwrap();
    let secret = "sentinel-var5-secret";
    let shaped = format!("ghp_{}", "Ab1".repeat(12));
    let store = store(&dir, &[secret]);
    let mut session = store.create().unwrap();
    let id = session.id().to_owned();
    session
        .put_blob(format!("output {secret} {shaped}").as_bytes())
        .unwrap();
    session
        .put_blob(&[b"\xff\xfe".as_slice(), secret.as_bytes()].concat())
        .unwrap();
    session
        .append(
            "user_message",
            json!({"text": format!("{secret} {shaped}"), secret: 1, "api_key": "opaque-value"}),
        )
        .unwrap();
    let mut with_secret = call("a");
    with_secret.arguments =
        json!({"command": format!("echo {secret}"), "password": "opaque-value"});
    session.emit_call(&with_secret).unwrap();
    session
        .record_result(&result("a", Outcome::Success, &shaped))
        .unwrap();
    assert!(!format!("{store:?} {session:?}").contains(secret));
    let path = session.path().to_owned();
    drop(session);
    // A torn line holding the secret must be scrubbed on its way into recovery/.
    let mut raw = fs::read(&path).unwrap();
    raw.extend_from_slice(format!("{{\"torn\":\"{secret}").as_bytes());
    fs::write(&path, raw).unwrap();
    drop(store.resume(&id).unwrap());
    store.list().unwrap();

    let written = files(dir.path());
    assert!(written.len() >= 6, "{written:?}");
    for file in written {
        let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
        for needle in [secret, shaped.as_str(), "opaque-value"] {
            assert!(!text.contains(needle), "{}", file.display());
        }
    }
}

// Windows closes the user's folder to others by itself.
#[cfg(unix)]
#[test]
fn state_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let session = store.create().unwrap();
    session.put_blob(b"x").unwrap();
    store.list().unwrap();
    let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
    for file in files(dir.path()) {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
    for sub in ["state", "state/sessions", "state/blobs"] {
        assert_eq!(mode(&dir.path().join(sub)), 0o700, "{sub}");
    }
}

#[test]
fn a_session_is_named_after_what_still_counts_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let mut session = store.create().unwrap();
    let mut told = |kind: &str, payload| {
        session.append(kind, payload).unwrap();
        store.list().unwrap()[0].title.clone()
    };
    let first = json!({"text": "a long text of a skill", "typed": "/fix it"});
    assert_eq!(told("user_message", first), "/fix it");
    // Until something else is said, that is still what the chat was about.
    assert_eq!(told("went_back", json!({"to": 1})), "/fix it");
    assert_eq!(told("user_message", json!({"text": "other"})), "other");
}

#[test]
fn listing_follows_jsonl_and_survives_a_bad_cache() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let (old, _) = new_session(&store);
    let mut session = store.create().unwrap();
    let new = session.id().to_owned();
    session
        .append("user_message", json!({"text": "fix  the\nbug"}))
        .unwrap();
    session.record_cost(&cost(Some("1.50"))).unwrap();

    let first = store.list().unwrap();
    assert_eq!(
        first.iter().map(|s| &s.id).collect::<Vec<_>>(),
        [&new, &old]
    );
    assert_eq!(
        (
            first[0].title.as_str(),
            first[0].events,
            first[0].cost_usd.as_str()
        ),
        ("fix the bug", 3, "1.50")
    );
    assert_eq!(store.list().unwrap(), first, "cached rows match");

    session.append("step_finished", json!({})).unwrap();
    assert_eq!(store.list().unwrap()[0].events, 4);

    let unknown = CostRecord {
        billing: "unknown".into(),
        ..cost(None)
    };
    session.record_cost(&unknown).unwrap();
    assert_eq!(store.list().unwrap()[0].cost_usd, "1.50+");

    let cache = dir.path().join("state/sessions.sqlite3");
    fs::write(&cache, b"not a sqlite database, not even slightly....").unwrap();
    assert_eq!(store.list().unwrap().len(), 2);
    let names: Vec<String> = files(&dir.path().join("state"))
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        names
            .iter()
            .any(|n| n.contains("sessions.sqlite3.corrupt-")),
        "{names:?}"
    );
    assert!(projection::Projection::open(&cache).is_ok());
}

fn picture(bytes: &[u8]) -> Media {
    Media {
        name: "a.png".into(),
        mime: "image/png",
        bytes: bytes.into(),
        width: 1,
        height: 1,
        original: (1, 1),
        ..Media::default()
    }
}

#[test]
fn a_picture_is_stored_as_it_is_and_only_by_its_name_in_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = store(&dir, &["hunter2-secret"]).create().unwrap();
    let kept = session
        .put_media(&picture(b"\x89PNG hunter2-secret"))
        .unwrap();
    assert!(kept.file.ends_with(".png"));
    session.emit_call(&call("a")).unwrap();
    let mut done = result("a", Outcome::Success, "ok");
    done.attachments = vec![kept];
    session.record_result(&done).unwrap();
    let saved = session.payloads(RESULT).next().unwrap().clone();
    let read: ToolResult = serde_json::from_value(saved).unwrap();
    assert_eq!(read, done);
    let content = session.media(&read.attachments[0]).unwrap();
    assert_eq!(content, b"\x89PNG hunter2-secret");
}

#[test]
fn a_result_without_pictures_is_written_as_before() {
    let old = json!({"call_id": "a", "outcome": "success", "content": "ok"});
    let read: ToolResult = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), old);
}

#[test]
fn only_what_was_stored_is_read_as_a_picture() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir, &[]);
    let session = store.create().unwrap();
    let kept = session.put_media(&picture(b"first")).unwrap();
    let blobs = store.root.join("blobs");
    fs::write(store.root.join("secret"), b"first").unwrap();
    let named = |file: &str| Attachment {
        file: file.into(),
        ..kept.clone()
    };
    let hash = kept.file.strip_suffix(".png").unwrap();
    for file in [
        "../secret",
        "../secret.png",
        "/etc/passwd",
        "",
        ".png",
        hash,
        &format!("{hash}.pdf"),
        &format!("../blobs/{hash}.png"),
    ] {
        assert!(session.media(&named(file)).is_none(), "{file}");
    }

    let path = blobs.join(&kept.file);
    fs::write(&path, b"other").unwrap();
    assert!(session.media(&kept).is_none(), "another content");
    // The next time it is stored, the right content is put there.
    session.put_media(&picture(b"first")).unwrap();
    assert!(session.media(&kept).is_some());

    // A history can come with a repository, and a click opens what it names.
    let path = session.store.whole_media(&kept).unwrap();
    let (hash, _) = kept.file.split_once('.').unwrap();
    std::fs::copy(&path, path.with_extension("desktop")).unwrap();
    let program = named(&format!("{hash}.desktop"));
    assert!(session.media(&program).is_some());
    assert!(session.store.whole_media(&program).is_none());

    #[cfg(unix)]
    {
        // As long as the picture itself, and with the right content behind it.
        let kept = session.put_media(&picture(b"nine byte")).unwrap();
        fs::write(store.root.join("secret"), b"nine byte").unwrap();
        let path = blobs.join(&kept.file);
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("../secret", &path).unwrap();
        assert!(session.media(&kept).is_none(), "a link leads elsewhere");
    }
}

#[test]
fn a_conversation_is_never_written_through_a_link() {
    if !crate::workspace::can_link() {
        return;
    }
    let id = "11111111-1111-4111-8111-111111111111";
    let (history, lock) = (
        format!("sessions/{id}.jsonl"),
        format!("sessions/{id}.lock"),
    );
    for (inside, link) in [
        ("sub", ""),
        ("sub", "sessions"),
        ("sub", "blobs"),
        ("sub", "recovery"),
        ("history", &history),
        ("made", &lock),
        ("made", "sessions.sqlite3"),
        ("notes.txt", "sessions.sqlite3-journal"),
        ("notes.txt", "sessions.sqlite3-wal"),
        ("notes.txt", "sessions.sqlite3-shm"),
    ] {
        let mut theirs = crate::state::tests::Theirs::new().unwrap();
        let project = tempfile::tempdir().unwrap();
        let state = project.path().join(crate::workspace::STATE_DIR);
        // One that was cut off, so that resuming it writes into every folder.
        let mut session = SessionStore::new(project.path().join("made"), Vec::new());
        let made = session.create().unwrap();
        let text = fs::read_to_string(made.path())
            .unwrap()
            .replace(made.id(), id);
        session.root = state.clone();
        let history = match link {
            _ if inside == "history" => theirs.path().join("history"),
            "" => theirs
                .path()
                .join("sub/sessions")
                .join(format!("{id}.jsonl")),
            "sessions" => theirs.path().join("sub").join(format!("{id}.jsonl")),
            _ => state.join("sessions").join(format!("{id}.jsonl")),
        };
        fs::create_dir_all(history.parent().unwrap()).unwrap();
        fs::write(history, text + "{\"cut").unwrap();
        theirs.settle();
        let at = if link.is_empty() {
            state.clone()
        } else {
            state.join(link)
        };
        theirs.link(inside, &at);

        let _ = session.list();
        let opened = [session.create().ok(), session.resume(id).ok()];
        for mut session in opened.into_iter().flatten() {
            let _ = session.put_blob(b"blob");
            let _ = session.put_media(&picture(b"picture"));
            let _ = session.append("note", json!({}));
        }
        theirs.assert_untouched(link);
    }
}
