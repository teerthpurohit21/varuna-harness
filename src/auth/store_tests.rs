use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[derive(Default)]
struct Held {
    values: HashMap<String, String>,
    unreadable: BTreeSet<String>,
    broken: bool,
    reads: usize,
    /// Becomes a directory during the next `set`, so the catalog write that follows fails.
    block: Option<PathBuf>,
}

/// An in-memory keyring. Clones share their content.
#[derive(Clone, Default)]
pub(in crate::auth) struct Memory(Arc<Mutex<Held>>);

impl Memory {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap()
    }

    pub fn break_all(&self) {
        self.held().broken = true;
    }
}

impl SecretBackend for Memory {
    fn get(&self, id: &str) -> Result<Option<String>> {
        let mut held = self.held();
        held.reads += 1;
        if held.broken || held.unreadable.contains(id) {
            return Err(Error::Credential("the OS keyring failed: locked".into()));
        }
        Ok(held.values.get(id).cloned())
    }

    fn set(&self, id: &str, value: &str) -> Result<()> {
        let mut held = self.held();
        if held.broken {
            return Err(Error::Credential("the OS keyring failed: locked".into()));
        }
        if let Some(path) = held.block.take() {
            std::fs::create_dir(path)?;
        }
        held.values.insert(id.into(), value.into());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<()> {
        let mut held = self.held();
        if held.broken {
            return Err(Error::Credential("the OS keyring failed: locked".into()));
        }
        held.values.remove(id);
        Ok(())
    }
}

/// The Windows Credential Manager: 2,560 bytes of UTF-16 in an entry, and here only so many entries.
struct Small {
    memory: Memory,
    room: usize,
}

impl SecretBackend for Small {
    fn get(&self, id: &str) -> Result<Option<String>> {
        self.memory.get(id)
    }

    fn set(&self, id: &str, value: &str) -> Result<()> {
        let is_new = !self.memory.held().values.contains_key(id);
        if value.encode_utf16().count() * 2 > 2560
            || (is_new && self.memory.held().values.len() == self.room)
        {
            return Err(Error::Credential("the OS keyring failed: too long".into()));
        }
        self.memory.set(id, value)
    }

    fn delete(&self, id: &str) -> Result<()> {
        self.memory.delete(id)
    }
}

fn on_windows(memory: &Memory, room: usize) -> Box<dyn SecretBackend> {
    let memory = memory.clone();
    Box::new(Parts(Small { memory, room }))
}

pub(in crate::auth) fn build(
    dir: &Path,
    memory: &Memory,
    env: &[(&str, &str)],
    refresh: Refresh,
) -> Arc<Store> {
    let env: HashMap<String, String> = env
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect();
    Arc::new(Store {
        dir: dir.into(),
        secrets: Box::new(memory.clone()),
        env: Box::new(move |name| env.get(name).cloned()),
        refresh,
        seen: Mutex::default(),
        reading: Mutex::default(),
    })
}

pub(in crate::auth) fn store(dir: &Path, memory: &Memory, env: &[(&str, &str)]) -> Arc<Store> {
    let revoked: Refresh =
        Box::new(|_, _| Box::pin(async { Err(Error::Credential("the grant was revoked".into())) }));
    build(dir, memory, env, revoked)
}

fn key(value: &str) -> Secret {
    Secret::Key(value.into())
}

fn oauth(access: &str, valid_for_secs: i64) -> Secret {
    Secret::OAuth {
        access: access.into(),
        refresh: Some(format!("refresh-of-{access}")),
        expires_at: Some(Utc::now() + chrono::Duration::seconds(valid_for_secs)),
        registration: None,
    }
}

async fn ids(store: &Arc<Store>, provider: &str, selector: Option<&str>) -> Vec<String> {
    let found = store.resolve(provider, selector).await.unwrap();
    found
        .into_iter()
        .map(|credential| credential.summary.id)
        .collect()
}

#[tokio::test]
async fn a_saved_secret_is_only_in_the_keyring() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), &Memory::default(), &[]);
    let saved = store
        .save(" OpenAI ", "", key(" sentinel-secret\n"))
        .unwrap();
    assert_eq!(
        (saved.id.as_str(), saved.kind.as_str()),
        ("openai/default", "key")
    );
    store
        .save("openai", "team", oauth("sentinel-access", 3600))
        .unwrap();

    for file in std::fs::read_dir(dir.path()).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains("sentinel"), "{text}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(CATALOG))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let found = store.resolve("openai", None).await.unwrap();
    let values: Vec<_> = found.iter().map(|c| c.secret.bearer()).collect();
    assert_eq!(values, ["sentinel-secret", "sentinel-access"]);
    assert!(!format!("{found:?}").contains("sentinel"));
}

#[tokio::test]
async fn order_is_selector_then_environment_then_label() {
    let dir = tempfile::tempdir().unwrap();
    let env = [
        ("OPENAI_API_KEY", "from-env"),
        ("ANTHROPIC_API_KEY", "other-provider"),
    ];
    let store = store(dir.path(), &Memory::default(), &env);
    for label in ["work", "home"] {
        store.save("openai", label, key("saved-key")).unwrap();
    }
    let env = "env:OPENAI_API_KEY";
    assert_eq!(
        ids(&store, "openai", None).await,
        [env, "openai/home", "openai/work"]
    );
    for selector in ["work", "openai/work"] {
        let order = ids(&store, "openai", Some(selector)).await;
        assert_eq!(order, ["openai/work", env, "openai/home"]);
    }
    // A selected account that is gone falls back to the others.
    assert_eq!(ids(&store, "openai", Some("removed")).await[0], env);
}

#[tokio::test]
async fn the_keyring_is_asked_only_for_the_credential_whose_turn_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let env = [("OPENAI_API_KEY", "from-env")];
    let store = store(dir.path(), &memory, &env);
    for label in ["home", "work"] {
        store.save("openai", label, key("saved-key")).unwrap();
    }
    for (selector, first, reads) in [(None, "from-env", 0), (Some("work"), "saved-key", 1)] {
        memory.held().reads = 0;
        let found = store.candidates("openai", selector).await.unwrap().usable;
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].secret.as_ref().unwrap().bearer(), first);
        assert_eq!(memory.held().reads, reads);
    }
}

#[tokio::test]
async fn revoked_and_unreadable_credentials_fall_through_to_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let store = store(dir.path(), &memory, &[]);
    store
        .save("openai", "a-revoked", oauth("old", -10))
        .unwrap();
    store.save("openai", "b-locked", key("locked-key")).unwrap();
    store.save("openai", "c-lost", key("lost-key")).unwrap();
    store.save("openai", "d-good", key("good-key")).unwrap();
    memory.held().unreadable.insert("openai/b-locked".into());
    memory.held().values.remove("openai/c-lost");
    assert_eq!(
        ids(&store, "openai", Some("a-revoked")).await,
        ["openai/d-good"]
    );

    store.remove("openai/d-good").unwrap();
    let error = store.resolve("openai", None).await.unwrap_err();
    assert!(matches!(error, Error::Credential(_)));
    let text = error.to_string();
    for part in [
        "revoked",
        "locked",
        "openai/c-lost",
        "varuna auth add openai",
        "OPENAI_API_KEY",
    ] {
        assert!(text.contains(part), "{part} is missing from: {text}");
    }
}

#[tokio::test]
async fn nothing_left_names_the_exact_fix_and_an_empty_variable_counts_as_absent() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let env = [("DEEPSEEK_API_KEY", " \n"), ("OPENAI_API_KEY", "")];
    let store = store(&missing, &Memory::default(), &env);
    assert!(store.list().unwrap().is_empty());
    let text = store
        .resolve("deepseek", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        text.contains("run `varuna auth add deepseek` or set DEEPSEEK_API_KEY"),
        "{text}"
    );
    let text = store.resolve("lan", None).await.unwrap_err().to_string();
    assert!(text.ends_with("run `varuna auth add lan`"), "{text}");
    assert!(
        !missing.exists(),
        "reading must not create the data directory"
    );
}

#[test]
fn every_variable_of_a_provider_is_read_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let env = [
        ("GEMINI_API_KEY", "one"),
        ("GOOGLE_API_KEY", "two"),
        ("CO_API_KEY", "three"),
        ("MODEL_API_KEY", "for whom?"),
        ("ANTHROPIC_AUTH_TOKEN", "for a gateway"),
        ("DIGITALOCEAN_ACCESS_TOKEN", "a whole account"),
        ("VERCEL_OIDC_TOKEN", "a project"),
    ];
    let found = store(dir.path(), &Memory::default(), &env).list().unwrap();
    let found = found
        .iter()
        .map(|one| (one.provider.as_str(), one.label.as_str()));
    assert_eq!(
        found.collect::<std::collections::BTreeSet<_>>(),
        [
            ("cohere", "CO_API_KEY"),
            ("gemini", "GEMINI_API_KEY"),
            ("gemini", "GOOGLE_API_KEY"),
        ]
        .into()
    );
}

#[tokio::test]
async fn a_key_works_with_every_oauth_credential_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(
        dir.path(),
        &Memory::default(),
        &[("OPENAI_API_KEY", "from-env")],
    );
    store.save("openai", "sub", oauth("revoked", -10)).unwrap();
    assert_eq!(
        ids(&store, "openai", Some("sub")).await,
        ["env:OPENAI_API_KEY"]
    );
}

#[tokio::test]
async fn a_login_that_gives_way_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let env = [("OPENAI_API_KEY", "from-env")];
    let store = store(dir.path(), &memory, &env);
    store.save("openai", "sub", oauth("revoked", -10)).unwrap();
    store.save("openai", "lost", key("lost-key")).unwrap();
    memory.held().values.remove("openai/lost");
    let lost = async |selector| {
        let found = store.candidates("openai", selector).await.unwrap();
        found.lost_login.unwrap_or_default()
    };
    assert_eq!(lost(None).await, "", "the key comes first");
    assert_eq!(lost(Some("lost")).await, "", "one key for another");
    let why = lost(Some("sub")).await;
    assert!(
        why.contains("openai/sub") && why.contains("revoked"),
        "{why}"
    );
}

#[tokio::test]
async fn a_login_that_cannot_be_renewed_without_a_network_does_not_give_way_to_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let offline: Refresh = Box::new(|_, _| {
        let error = Error::backend("openai", BackendErrorKind::Offline, "no network");
        Box::pin(async { Err(error) })
    });
    let env = [("OPENAI_API_KEY", "from-env")];
    let store = build(dir.path(), &Memory::default(), &env, offline);
    store.save("openai", "sub", oauth("old", -10)).unwrap();
    let found = store.candidates("openai", Some("sub")).await.unwrap();
    let order: Vec<_> = found.usable.iter().map(|c| c.summary.id.as_str()).collect();
    assert_eq!(order, ["openai/sub", "env:OPENAI_API_KEY"]);
    assert!(found.usable[0].secret.is_none(), "renewed when it is used");
    assert!(found.lost_login.is_none(), "nothing is wrong with it");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_value_is_refreshed_once_for_all_callers() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let refresh: Refresh = Box::new(move |provider, old| {
        counter.fetch_add(1, Ordering::SeqCst);
        assert_eq!((provider.as_str(), old.bearer()), ("openai", "old-access"));
        Box::pin(async {
            tokio::task::yield_now().await;
            Ok(oauth("new-access", 3600))
        })
    });
    let store = build(dir.path(), &memory, &[], refresh);
    store
        .save("openai", "sub", oauth("old-access", -10))
        .unwrap();

    let all = futures::future::join_all((0..8).map(|_| {
        let store = store.clone();
        tokio::spawn(async move { store.resolve("openai", None).await })
    }));
    for found in all.await {
        assert_eq!(found.unwrap().unwrap()[0].secret.bearer(), "new-access");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(memory.held().values["openai/sub"].contains("refresh-of-new-access"));
    // Old values may already be in a transcript, so they stay redacted.
    let known = store.known_secrets();
    for value in [
        "old-access",
        "refresh-of-old-access",
        "new-access",
        "refresh-of-new-access",
    ] {
        assert!(known.contains(&value.to_string()), "{value}");
    }
}

#[tokio::test]
async fn giving_up_on_a_renewal_does_not_lose_the_new_refresh_token() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let refresh: Refresh = Box::new(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(oauth("new-access", 3600))
        })
    });
    let store = build(dir.path(), &Memory::default(), &[], refresh);
    store.save("openai", "sub", oauth("old", -10)).unwrap();
    let waiting = async {
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        _ = store.resolve("openai", None) => panic!("the renewal is still running"),
        () = waiting => {}
    }
    let found = store.resolve("openai", None).await.unwrap();
    assert_eq!(found[0].secret.bearer(), "new-access");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_dead_login_is_asked_about_once_and_only_loses_its_refresh_token() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let refresh: Refresh = Box::new(move |_, _| {
        let call = counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Err(match call {
                // Nothing wrong with the login itself.
                0 => Error::backend("openai", BackendErrorKind::Transport, "no network"),
                _ => Error::Credential("the grant was revoked".into()),
            })
        })
    });
    let store = build(dir.path(), &memory, &[], refresh);
    store.save("openai", "sub", oauth("old", -10)).unwrap();
    let error = store.resolve("openai", None).await.unwrap_err();
    assert_eq!(error.to_string(), "openai: no network");
    for (problem, asked) in [("revoked", 2), ("expired", 2)] {
        let error = store.resolve("openai", None).await.unwrap_err();
        assert!(matches!(error, Error::Credential(_)));
        let text = error.to_string();
        assert!(
            text.contains(problem) && text.contains("varuna auth login openai"),
            "{text}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), asked);
    }
    assert_eq!(store.list().unwrap().len(), 1);
}

#[tokio::test]
async fn a_login_stored_by_an_older_version_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let store = store(dir.path(), &memory, &[]);
    store.save("openai", "sub", oauth("new", 3600)).unwrap();
    let old = r#"{"access":"old-access","refresh":"r","expires_at":null}"#;
    memory.held().values.insert("openai/sub".into(), old.into());
    let found = store.resolve("openai", None).await.unwrap();
    assert_eq!(found[0].secret.bearer(), "old-access");
}

#[tokio::test]
async fn a_login_too_long_for_one_windows_entry_is_saved_renewed_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let long = |start: &str| format!("{start}{}", "x".repeat(4000));
    let store = Store {
        dir: dir.path().into(),
        secrets: on_windows(&memory, 99),
        env: Box::new(|_| None),
        refresh: Box::new(move |_, _| Box::pin(async move { Ok(oauth(&long("new"), 3600)) })),
        seen: Mutex::default(),
        reading: Mutex::default(),
    };
    let store = Arc::new(store);
    store
        .save("openai", "sub", oauth(&long("old"), -10))
        .unwrap();
    let entries = memory.held().values.len();
    assert!(entries > 1);
    // Renewed on the way, and later read as it was stored.
    for _ in 0..2 {
        let found = store.resolve("openai", None).await.unwrap();
        assert_eq!(found[0].secret.bearer(), long("new"));
        assert_eq!(memory.held().values.len(), entries, "old parts are left");
    }
    store.save("openai", "sub", key("short-key")).unwrap();
    assert_eq!(memory.held().values.len(), 1);
    assert_eq!(memory.held().values["openai/sub"], "short-key");

    store
        .save("openai", "sub", oauth(&long("last"), 3600))
        .unwrap();
    store.remove("openai/sub").unwrap();
    assert!(memory.held().values.is_empty());
}

#[test]
fn a_long_value_is_replaced_whole_or_not_at_all() {
    let memory = Memory::default();
    let (old, new) = ("ö".repeat(1500), "n".repeat(3000));
    on_windows(&memory, 99).set("openai/sub", &old).unwrap();
    let entries = memory.held().values.len();
    let full = on_windows(&memory, entries + 1);
    assert!(full.set("openai/sub", &new).is_err());
    assert_eq!(full.get("openai/sub").unwrap(), Some(old));
    assert_eq!(memory.held().values.len(), entries, "new parts are left");

    // A crash can leave them, and can lose one. That is as good as no value.
    on_windows(&memory, 99).set("openai/sub", &new).unwrap();
    let ids: Vec<String> = memory.held().values.keys().cloned().collect();
    let part = ids.iter().find(|id| *id != "openai/sub").unwrap();
    memory.held().values.remove(part);
    assert_eq!(full.get("openai/sub").unwrap(), None);
}

#[test]
fn a_value_that_older_versions_saved_in_one_windows_entry_still_loads() {
    let memory = Memory::default();
    for old in [
        "sk-key".to_owned(),
        format!(r#"{{"access":"{}"}}"#, "x".repeat(1200)),
    ] {
        let saved = (String::from("openai/sub"), old.clone());
        memory.held().values.extend([saved]);
        assert_eq!(
            on_windows(&memory, 99).get("openai/sub").unwrap(),
            Some(old)
        );
    }
}

#[test]
fn a_value_replaced_while_it_is_read_is_the_old_or_the_new_one_but_no_mixture() {
    /// Another Varuna, which saves `new` once the first entry was read.
    struct Busy {
        memory: Memory,
        new: Mutex<Option<String>>,
    }
    impl SecretBackend for Busy {
        fn get(&self, id: &str) -> Result<Option<String>> {
            if id != "openai/sub"
                && let Some(new) = self.new.lock().unwrap().take()
            {
                Parts(self.memory.clone()).set("openai/sub", &new)?;
            }
            self.memory.get(id)
        }
        fn set(&self, _: &str, _: &str) -> Result<()> {
            unreachable!()
        }
        fn delete(&self, _: &str) -> Result<()> {
            unreachable!()
        }
    }
    let memory = Memory::default();
    let (old, new) = ("o".repeat(3000), "n".repeat(3000));
    Parts(memory.clone()).set("openai/sub", &old).unwrap();
    let busy = Parts(Busy {
        memory,
        new: Mutex::new(Some(new.clone())),
    });
    assert_eq!(busy.get("openai/sub").unwrap(), Some(new));
}

#[test]
fn the_host_id_is_made_once() {
    let dir = tempfile::tempdir().unwrap();
    let id = store(dir.path(), &Memory::default(), &[])
        .host_id()
        .unwrap();
    let uuid = id.strip_prefix("urn:uuid:").unwrap();
    assert_eq!(uuid.parse::<uuid::Uuid>().unwrap().get_version_num(), 4);
    let again = store(dir.path(), &Memory::default(), &[]);
    assert_eq!(again.host_id().unwrap(), id);
}

#[test]
fn no_keyring_means_nothing_is_saved_and_the_message_offers_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    memory.break_all();
    let store = store(dir.path(), &memory, &[]);
    let error = store
        .save("deepseek", "work", key("sentinel-secret"))
        .unwrap_err();
    let lost = Error::Credential(String::new());
    assert_eq!(error.exit_code(), lost.exit_code());
    let text = error.to_string();
    assert!(
        text.contains("set DEEPSEEK_API_KEY") && !text.contains("sentinel"),
        "{text}"
    );
    assert!(!text.contains("Reconnect"), "nothing was connected: {text}");
    assert!(text.contains("never in a file"), "{text}");
    if cfg!(target_os = "linux") {
        assert!(
            text.contains("GNOME Keyring") && text.contains("KWallet"),
            "{text}"
        );
    }
    assert!(!dir.path().join(CATALOG).exists());
}

#[test]
fn a_failed_catalog_write_undoes_the_keyring_write() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let store = store(dir.path(), &memory, &[]);
    for before in [None, Some("first-key".to_string())] {
        let catalog = dir.path().join(CATALOG);
        memory.held().values.clear();
        memory
            .held()
            .values
            .extend(before.clone().map(|value| ("openai/work".into(), value)));
        memory.held().block = Some(catalog.clone());
        assert!(store.save("openai", "work", key("second-key")).is_err());
        assert_eq!(memory.held().values.get("openai/work").cloned(), before);
        std::fs::remove_dir(catalog).unwrap();
    }
}

#[test]
fn saving_again_replaces_and_removing_forgets_both_halves() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let store = store(dir.path(), &memory, &[("OPENAI_API_KEY", "from-env")]);
    store.save("openai", "work", key("first-key")).unwrap();
    store.save("openai", "work", key("second-key")).unwrap();
    store.save("anthropic", "work", key("other-key")).unwrap();
    let listed: Vec<_> = store.list().unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(
        listed,
        ["anthropic/work", "env:OPENAI_API_KEY", "openai/work"]
    );
    assert_eq!(memory.held().values["openai/work"], "second-key");

    // A keyring that refuses leaves the entry in place, so the user can try again.
    memory.held().broken = true;
    assert!(store.remove("openai/work").is_err());
    memory.held().broken = false;
    store.remove("openai/work").unwrap();
    assert!(!memory.held().values.contains_key("openai/work"));
    assert_eq!(store.list().unwrap().len(), 2);

    assert!(
        store
            .remove("openai/work")
            .unwrap_err()
            .to_string()
            .contains("varuna auth list")
    );
    let text = store.remove("env:OPENAI_API_KEY").unwrap_err().to_string();
    assert!(text.contains("unset OPENAI_API_KEY"), "{text}");
}

#[test]
fn bad_input_is_refused_without_repeating_it() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let store = store(dir.path(), &memory, &[]);
    for (provider, label, value) in [
        ("openai", "work", "  "),
        ("openai", "work", "sentinel key"),
        ("openai", "work", "sentinel\u{e9}"),
        ("openai", "my sentinel-key", "sentinel-key"),
        ("openai", "a\nb", "sentinel-key"),
        ("", "work", "sentinel-key"),
        ("open/ai", "work", "sentinel-key"),
    ] {
        let error = store.save(provider, label, key(value)).unwrap_err();
        assert!(!error.to_string().contains("sentinel"), "{error}");
    }
    assert!(memory.held().values.is_empty());
}

#[tokio::test]
async fn a_damaged_catalog_is_reported_without_its_content_and_spares_environment_keys() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(CATALOG), r#"{"key": "sentinel"}"#).unwrap();
    let store = store(
        dir.path(),
        &Memory::default(),
        &[("OPENAI_API_KEY", "from-env")],
    );
    let text = store.list().unwrap_err().to_string();
    assert!(
        text.contains(CATALOG) && !text.contains("sentinel"),
        "{text}"
    );
    assert!(store.resolve("anthropic", None).await.is_err());
    assert_eq!(ids(&store, "openai", None).await, ["env:OPENAI_API_KEY"]);
    assert_eq!(store.known_secrets(), ["from-env"]);
}

#[test]
fn known_secrets_reads_each_saved_credential_once_and_no_keyring_without_any() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Memory::default();
    let env = [("OPENAI_API_KEY", "env-secret"), ("GEMINI_API_KEY", "none")];
    let first = store(dir.path(), &memory, &env);
    assert_eq!(
        first.known_secrets(),
        ["env-secret"],
        "a placeholder is not a secret"
    );
    assert_eq!(memory.held().reads, 0);

    first.save("openai", "work", key("saved-secret")).unwrap();
    first
        .save("openai", "locked", key("locked-secret"))
        .unwrap();
    memory.held().unreadable.insert("openai/locked".into());
    memory.held().reads = 0;
    // A new process: nothing seen yet.
    let second = store(dir.path(), &memory, &env);
    for _ in 0..3 {
        assert_eq!(second.known_secrets(), ["env-secret", "saved-secret"]);
    }
    assert_eq!(memory.held().reads, 2);
}

#[cfg(target_os = "linux")]
const NO_BUS: &str = "unix:path=/nonexistent/varuna-test-bus";

/// The real adapter, in a child process whose session bus does not exist.
#[cfg(target_os = "linux")]
#[test]
fn the_real_keyring_adapter_fails_cleanly_inside_tokio_when_there_is_no_service() {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "auth::store::tests::no_service_child",
            "--ignored",
            "--nocapture",
        ])
        .env("DBUS_SESSION_BUS_ADDRESS", NO_BUS)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && output.contains("1 passed"),
        "{output}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "run by the test above"]
async fn no_service_child() {
    // Never the real keyring.
    if std::env::var("DBUS_SESSION_BUS_ADDRESS").as_deref() != Ok(NO_BUS) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Store {
        dir: dir.path().into(),
        secrets: Box::new(Keyring),
        env: Box::new(|_| None),
        refresh: Box::new(|_, _| unreachable!()),
        seen: Mutex::default(),
        reading: Mutex::default(),
    };
    let text = store
        .save("openai", "work", key("sentinel"))
        .unwrap_err()
        .to_string();
    assert!(
        text.contains("set OPENAI_API_KEY") && !text.contains("sentinel"),
        "{text}"
    );
    assert!(!dir.path().join(CATALOG).exists());
}
