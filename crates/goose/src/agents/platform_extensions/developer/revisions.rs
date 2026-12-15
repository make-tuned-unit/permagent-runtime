//! Optimistic concurrency for ordinary native developer sessions. A revision
//! belongs to a reader, not a client instance (clients can be recreated).
//! Retain only the last observed hash per reader/path. Ten intervening edits
//! consequently require one reread and cannot grow a queue of notifications.
use lru::LruCache;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

type Key = (String, PathBuf);
// A missing leaf is also an observation. Two agents that both check for
// absence before creating a file must not silently replace one another.
type Readers = LruCache<Key, Option<blake3::Hash>>;

// Bound process lifetime memory, and avoid blocking every checkout during IO.
// Only in-process native tools share these locks. External writers may still
// race a replacement after the last read. An evicted observation is unknown.
const SHARDS: usize = 64;
static FILES: LazyLock<[Mutex<Readers>; SHARDS]> = LazyLock::new(|| {
    std::array::from_fn(|_| Mutex::new(Readers::new(NonZeroUsize::new(256).unwrap())))
});

pub(super) struct FileAccess {
    readers: MutexGuard<'static, Readers>,
    key: Option<Key>,
}

// The parent directories may not exist yet on a first read. Resolve aliases
// in the existing prefix so creating the directories doesn't change the key.
fn revision_path(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        let mut resolved = match ancestor.canonicalize() {
            Ok(resolved) => resolved,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => break,
        };
        if ancestor != path {
            for part in path
                .strip_prefix(ancestor)
                .expect("path ancestor")
                .components()
            {
                match part {
                    Component::ParentDir => {
                        resolved.pop();
                    }
                    Component::Normal(name) => resolved.push(name),
                    _ => {}
                }
            }
        }
        return resolved;
    }
    path.to_owned()
}

impl FileAccess {
    pub fn lock(path: &Path, session: Option<&str>) -> Self {
        let canonical = revision_path(path);
        let mut hasher = DefaultHasher::new();
        canonical.hash(&mut hasher);
        let readers = FILES[hasher.finish() as usize % SHARDS]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Self {
            readers,
            key: session.map(|id| (id.to_owned(), canonical)),
        }
    }

    pub fn observed(&mut self, bytes: Option<&[u8]>) {
        if let Some(key) = &self.key {
            self.readers.put(key.clone(), bytes.map(blake3::hash));
        }
    }

    pub fn stale(&mut self, current: Option<&[u8]>) -> bool {
        self.key
            .as_ref()
            .and_then(|key| self.readers.get(key))
            .is_some_and(|seen| *seen != current.map(blake3::hash))
    }
}
