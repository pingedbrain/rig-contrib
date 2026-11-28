use super::*;

#[tokio::test]
async fn in_memory_forgets_the_oldest_context_past_the_limit() {
    let store = InMemory::new(2);
    let hi = || vec![Message::user("hi")];
    store.append("a", hi()).await.unwrap();
    store.append("b", hi()).await.unwrap();
    store.append("a", hi()).await.unwrap(); // an existing context does not count again
    assert_eq!(store.load("a").await.unwrap().len(), 2);
    store.append("c", hi()).await.unwrap();
    assert!(
        store.load("a").await.unwrap().is_empty(),
        "oldest context forgotten"
    );
    assert_eq!(store.load("b").await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_rig_memory_store_keeps_conversations_across_handles() {
    let shared = rig_memory::MemoryStore::default();
    let one = Persistent(shared.clone());
    one.append(
        "ctx",
        vec![Message::user("hi"), Message::assistant("hello")],
    )
    .await
    .unwrap();
    let other = Persistent(shared); // a second server on the same store
    other
        .append("ctx", vec![Message::user("again")])
        .await
        .unwrap();
    assert_eq!(one.load("ctx").await.unwrap().len(), 3);
    assert!(one.load("new").await.unwrap().is_empty());
}

#[test]
fn context_ids_that_could_escape_a_file_store_are_refused() {
    assert!(valid_context_id("019a2b3c-4d5e-7f00-8a9b-0c1d2e3f4a5b"));
    assert!(valid_context_id("user_42"));
    for bad in [
        "",
        "../etc/passwd",
        "a/b",
        "..",
        "a.b",
        "con text",
        &"x".repeat(129),
    ] {
        assert!(!valid_context_id(bad), "{bad:?}");
    }
}

/// A store that yields on every read, so concurrent appends interleave.
#[derive(Clone)]
struct Yielding(rig_memory::MemoryStore);

impl AsyncStore for Yielding {
    async fn read_log_async(&self, name: &str) -> std::io::Result<Vec<u8>> {
        tokio::task::yield_now().await;
        self.0.read_log_async(name).await
    }

    async fn append_log_async(
        &self,
        name: &str,
        len: u64,
        bytes: &[u8],
    ) -> Result<(), rig_memory::LogWriteError> {
        self.0.append_log_async(name, len, bytes).await
    }

    async fn replace_log_async(
        &self,
        name: &str,
        len: u64,
        bytes: &[u8],
    ) -> Result<(), rig_memory::LogWriteError> {
        self.0.replace_log_async(name, len, bytes).await
    }

    async fn read_file_async(&self, name: &str) -> std::io::Result<Vec<u8>> {
        self.0.read_file_async(name).await
    }

    async fn write_file_async(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.write_file_async(name, bytes).await
    }
}

#[tokio::test]
async fn concurrent_appends_to_one_context_keep_every_turn() {
    // Three writers lose at most two races each, so SAVE_ATTEMPTS is enough.
    let store = Persistent(Yielding(rig_memory::MemoryStore::default()));
    let (a, b, c) = tokio::join!(
        store.append("ctx", vec![Message::user("turn A")]),
        store.append("ctx", vec![Message::user("turn B")]),
        store.append("ctx", vec![Message::user("turn C")]),
    );
    a.unwrap();
    b.unwrap();
    c.unwrap();
    let saved = format!("{:?}", store.load("ctx").await.unwrap());
    for turn in ["turn A", "turn B", "turn C"] {
        assert!(saved.contains(turn), "{turn} was lost");
    }
}

/// A store whose every save loses to another writer. It counts the saves.
#[derive(Clone, Default)]
struct Contended(Arc<std::sync::atomic::AtomicUsize>);

impl Contended {
    fn lose(&self) -> Result<(), rig_memory::LogWriteError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(rig_memory::LogWriteError::Changed)
    }
}

impl AsyncStore for Contended {
    async fn read_log_async(&self, _name: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    async fn append_log_async(
        &self,
        _name: &str,
        _len: u64,
        _bytes: &[u8],
    ) -> Result<(), rig_memory::LogWriteError> {
        self.lose()
    }

    async fn replace_log_async(
        &self,
        _name: &str,
        _len: u64,
        _bytes: &[u8],
    ) -> Result<(), rig_memory::LogWriteError> {
        self.lose()
    }

    async fn read_file_async(&self, _name: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    async fn write_file_async(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_save_that_keeps_losing_gives_up_after_save_attempts() {
    let writes = Contended::default();
    let store = Persistent(writes.clone());
    assert!(
        store
            .append("ctx", vec![Message::user("hi")])
            .await
            .is_err()
    );
    assert_eq!(
        writes.0.load(std::sync::atomic::Ordering::SeqCst),
        SAVE_ATTEMPTS
    );
}
