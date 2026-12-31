//! The `ConfigLayer` — `jinn.toml` as one in-memory, reloadable,
//! read+write document.
//!
//! A [`ConfigLayer`] is a cheap `Clone` handle over a shared in-memory
//! [`DocumentMut`]. Every clone reads the same live snapshot, so a
//! consumer holds the handle and reads through it at the point of use
//! rather than caching a value: a [`reload`] makes an externally-edited
//! `jinn.toml` visible to every subsequent read with no restart and no
//! propagation message.
//!
//! Reads are typed through [`Configurable`], so nothing outside a
//! section's own `impl` names its key. Writes go through the
//! comment-preserving [`DocumentPatcher`], so a save keeps the user's
//! comments, key order, sibling sections, and any table this layer does
//! not model.

use marked_path::MarkedPathAccess as _;
use marked_path::{Absolute, MarkedPathBuf};
use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use error_stack::{Report, ResultExt};
use jinn_common::toml_patch::{DocumentPatcher, PatchError};
use parking_lot::RwLock;
use toml_edit::{DocumentMut, Item, Table};

use crate::configurable::{ConfigList, ConfigSectionError, Configurable};

/// The configuration layer: a live, typed, read+write view of the
/// configuration document.
///
/// Consumers read at the point of use and never cache: the handle is
/// cheap to clone and every read observes the current snapshot. A read
/// hands back an [`Arc`] to the memoized value, so holding one costs a
/// refcount bump and a value held across a swap keeps showing what it
/// was read at — the next read shows the new document.
#[derive(Debug, Clone)]
pub struct ConfigLayer {
    inner: Arc<ConfigInner>,
}

/// The shared state behind every [`ConfigLayer`] handle.
struct ConfigInner {
    /// The decor-preserving document; the authoritative in-memory state.
    doc: RwLock<DocumentMut>,
    /// Where the document is persisted, for `reload` and `put`.
    storage: RwLock<Arc<dyn ConfigDocumentStorage>>,
    /// Sections registered for `validate()`, in registration order.
    registry: RwLock<Vec<RegisteredSection>>,
    /// Each section's parsed value for the current document generation,
    /// keyed by the section's dotted key. Filled on first read, emptied
    /// by every document swap, so a section parses once per generation.
    memo: RwLock<HashMap<&'static str, Arc<dyn Any + Send + Sync>>>,
    /// How many times a section was parsed. Test observation of the
    /// memo's once-per-generation contract; nothing in production reads it.
    section_parses: AtomicU64,
}

impl std::fmt::Debug for ConfigInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigInner")
            .field("backend", &self.storage.read().name())
            .field("registered_sections", &self.registry.read().len())
            .field("memoized_sections", &self.memo.read().len())
            .finish_non_exhaustive()
    }
}

/// One registered section, captured type-erased so `validate` can
/// fail-fast on a malformed table without naming the type.
#[derive(Clone)]
struct RegisteredSection {
    key: &'static str,
    type_name: &'static str,
    check: SectionCheck,
}

/// The type-erased "does this table deserialize" check a registered
/// section carries, so `validate` never has to name the section's type.
///
/// Public because [`ConfigLayer::register_raw_check`] hands the same
/// shape to a domain: a closure receiving the table at its key, failing
/// with a [`ConfigSectionError`] when the configuration as a whole is
/// inconsistent.
pub type SectionCheck = Arc<dyn Fn(&toml::Table) -> Result<(), ConfigSectionError> + Send + Sync>;

impl std::fmt::Debug for RegisteredSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredSection")
            .field("key", &self.key)
            .field("type_name", &self.type_name)
            .finish_non_exhaustive()
    }
}

/// Why a config document could not be loaded or saved.
#[derive(Debug, wherror::Error)]
pub enum ConfigError {
    /// The backing store could not be read or written.
    #[error("config document storage failed: {detail}")]
    Storage {
        /// The underlying failure.
        detail: String,
    },
    /// The document on disk is not valid TOML.
    #[error("config document is not valid TOML: {detail}")]
    Malformed {
        /// The parser's complaint.
        detail: String,
    },
    /// A section's value could not be serialized back to TOML.
    #[error("config section could not be serialized: {detail}")]
    Serialize {
        /// The serializer's complaint.
        detail: String,
    },
    /// A section's value did not fit the shape the document expects.
    #[error("config section [{key}] is not a table")]
    NotATable {
        /// The section's dotted key.
        key: &'static str,
    },
    /// The patcher could not apply the new value onto the document.
    #[error("config document could not be patched: {detail}")]
    Patch {
        /// The patcher's complaint.
        detail: String,
    },
    /// The document parses, but a registered section check rejected the
    /// candidate as a whole — the values are internally inconsistent.
    #[error("config values rejected: {detail}")]
    Rejected {
        /// The section check's complaint, naming the section.
        detail: String,
    },
}

/// Reads and writes the configuration document.
///
/// The trait is the seam that keeps tests off a real `~/.config`: the
/// in-memory backend serves a document the test owns, so a `put` can be
/// asserted byte-for-byte without touching disk.
pub trait ConfigDocumentStorage: Send + Sync + 'static {
    /// The backend's name, for debugging.
    fn name(&self) -> &'static str;

    /// Reads and parses the document.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Storage`] when the read fails, and
    /// [`ConfigError::Malformed`] when the bytes are not valid TOML.
    fn read(&self) -> Result<DocumentMut, Report<ConfigError>>;

    /// Reads the document, requiring it to exist.
    ///
    /// The live-reload path uses this: a document that vanished since
    /// launch is a refusal, not a reset to defaults. [`Self::read`]
    /// treats a missing file as a fresh install, which is the right
    /// contract at launch — there is nothing to preserve — and the
    /// wrong one at reload, where dropping the snapshot would silently
    /// revert the running program's configuration.
    ///
    /// The default delegates to [`Self::read`], which suits the
    /// in-memory backends whose document is always present; the
    /// filesystem backend overrides it.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Storage`] when the document does not
    /// exist or cannot be read, and [`ConfigError::Malformed`] when
    /// the bytes are not valid TOML.
    fn read_existing(&self) -> Result<DocumentMut, Report<ConfigError>> {
        self.read()
    }

    /// Persists the document.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Storage`] when the write fails.
    fn write(&self, doc: &DocumentMut) -> Result<(), Report<ConfigError>>;
}

/// The production backend: the document lives at a path on disk.
#[derive(Debug)]
pub struct FilesystemConfigStorage {
    path: MarkedPathBuf<Absolute>,
}

impl FilesystemConfigStorage {
    /// A backend over the user's `jinn.toml` in the platform config dir.
    #[must_use]
    pub fn default_path() -> Self {
        Self {
            path: jinn_common::app_paths::AppPaths::default().preferences_path(),
        }
    }

    /// Points a backend at the document's path.
    #[must_use]
    pub fn new(path: MarkedPathBuf<Absolute>) -> Self {
        Self { path }
    }

    /// The document's path.
    #[must_use]
    pub fn path(&self) -> &MarkedPathBuf<Absolute> {
        &self.path
    }
}

impl ConfigDocumentStorage for FilesystemConfigStorage {
    fn name(&self) -> &'static str {
        "FilesystemConfigStorage"
    }

    fn read(&self) -> Result<DocumentMut, Report<ConfigError>> {
        // A missing document is a fresh install, not a failure: the
        // caller materializes an empty one and every section reads its
        // default.
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(DocumentMut::new());
            }
            // The live config path failing to read is not best-effort:
            // silently continuing would run on defaults the user never
            // chose.
            Err(error) => {
                tracing::warn!(
                    path = %self.path,
                    %error,
                    "config document exists but could not be read; falling back to an empty document"
                );
                return Ok(DocumentMut::new());
            }
        };
        text.parse::<DocumentMut>()
            .change_context(ConfigError::Malformed {
                detail: format!("{} is not valid TOML", self.path),
            })
    }

    fn read_existing(&self) -> Result<DocumentMut, Report<ConfigError>> {
        // Missing at reload time is a refusal: whatever removed the file
        // (a sync client mid-flight, an rm) must not cost the running
        // program its configuration. The empty-document default belongs
        // to the launch path only.
        if !self.path.as_path().exists() {
            return Err(Report::new(ConfigError::Storage {
                detail: format!("{} is gone; refusing to reload to defaults", self.path),
            }));
        }
        self.read()
    }

    fn write(&self, doc: &DocumentMut) -> Result<(), Report<ConfigError>> {
        std::fs::write(&self.path, doc.to_string()).change_context(ConfigError::Storage {
            detail: format!("failed to write {}", self.path),
        })
    }
}

/// The test backend: the document lives in the process.
#[derive(Debug, Default)]
pub struct InMemoryConfigStorage {
    doc: RwLock<DocumentMut>,
    /// When set, `read` fails as if the document were corrupt — the
    /// seam a test uses to drive the failure paths that a real file
    /// would otherwise need a deliberately malformed write to reach.
    broken: RwLock<bool>,
}

impl InMemoryConfigStorage {
    /// Seeds a backend with a document.
    #[must_use]
    pub fn new(doc: DocumentMut) -> Self {
        Self {
            doc: RwLock::new(doc),
            broken: RwLock::new(false),
        }
    }

    /// The document's current text, for asserting what a save wrote.
    #[must_use]
    pub fn text(&self) -> String {
        self.doc.read().to_string()
    }

    /// Makes `read` fail as if the document were unparseable.
    pub fn set_broken(&self, broken: bool) {
        *self.broken.write() = broken;
    }

    /// Replaces the stored document, as an editor saving the file would.
    ///
    /// What the "disk" says changes; the layer's live snapshot does not,
    /// until it reloads.
    pub fn set_document(&self, doc: DocumentMut) {
        *self.doc.write() = doc;
    }
}

impl ConfigDocumentStorage for InMemoryConfigStorage {
    fn name(&self) -> &'static str {
        "InMemoryConfigStorage"
    }

    fn read(&self) -> Result<DocumentMut, Report<ConfigError>> {
        if *self.broken.read() {
            return Err(Report::new(ConfigError::Malformed {
                detail: "in-memory document is marked broken".to_owned(),
            }));
        }
        Ok(self.doc.read().clone())
    }

    fn write(&self, doc: &DocumentMut) -> Result<(), Report<ConfigError>> {
        *self.doc.write() = doc.clone();
        Ok(())
    }
}

impl ConfigLayer {
    /// Loads the document through `storage` and returns the layer.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Storage`] or [`ConfigError::Malformed`]
    /// when the document cannot be read or parsed.
    pub fn load(storage: Arc<dyn ConfigDocumentStorage>) -> Result<Self, Report<ConfigError>> {
        let doc = storage.read()?;
        Ok(Self {
            inner: Arc::new(ConfigInner {
                doc: RwLock::new(doc),
                storage: RwLock::new(storage),
                registry: RwLock::new(Vec::new()),
                memo: RwLock::new(HashMap::new()),
                section_parses: AtomicU64::new(0),
            }),
        })
    }

    /// The backend's name, for debugging.
    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        self.inner.storage.read().name()
    }

    /// The current document's text, as the layer holds it.
    #[must_use]
    pub fn document_text(&self) -> String {
        self.inner.doc.read().to_string()
    }

    /// Registers a section for launch-time fail-fast validation.
    ///
    /// Registering is how a section opts into [`Self::validate`]. A
    /// section nobody registered is simply never validated — reads of it
    /// still fail loudly, just at the read rather than at launch.
    pub fn register<T: Configurable>(&self) -> &Self {
        let check = |table: &toml::Table| T::from_table(table).map(|_| ());
        self.inner.registry.write().push(RegisteredSection {
            key: T::KEY,
            type_name: std::any::type_name::<T>(),
            check: Arc::new(check),
        });
        self
    }

    /// Registers a cross-section check under an umbrella key.
    ///
    /// A raw check rides the same registry a [`Configurable`] section
    /// does — [`Self::validate`] and [`Self::reload_validated`] run it
    /// in registration order, exactly like a section check — but its
    /// closure names no section type: it receives the table at `key`
    /// whole, so one function may read several sibling sections and
    /// reject the configuration as a whole. The layer stays ignorant of
    /// what the check compares; the domain that owns both sections
    /// registers the rule.
    ///
    /// An absent `key` skips the check, the same absence-is-a-default
    /// contract a section follows.
    pub fn register_raw_check(&self, key: &'static str, check: SectionCheck) -> &Self {
        self.inner.registry.write().push(RegisteredSection {
            key,
            type_name: "<raw check>",
            check,
        });
        self
    }

    /// Reads the live value of `T`'s section.
    ///
    /// The value is memoized per document generation: the first read after
    /// a load or a swap parses the section once, and every later read hands
    /// back an [`Arc`] to that same value. Only the section's own table is
    /// copied out of the document, under the read guard; the parse runs
    /// outside it, so a slow section never holds the lock against a
    /// concurrent writer. A failed parse is never memoized — a malformed
    /// section reports its error on every read until a swap fixes it.
    ///
    /// An [`Arc`] held across a swap keeps the value it was read at; the
    /// next read observes the new document.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigSectionError::NotATable`] when a path segment is
    /// not a table, and [`ConfigSectionError::Malformed`] when the
    /// table does not deserialize. An absent section at any depth is
    /// *not* an error — it reads `T::default()`.
    pub fn get<T: Configurable>(&self) -> Result<Arc<T>, ConfigSectionError> {
        if let Some(cached) = self.memoized::<T>() {
            return Ok(cached);
        }
        let parsed = self.parse_section::<T>()?;
        Ok(self.memoize(parsed))
    }

    /// The memoized value for `T`, when this generation has already parsed it.
    fn memoized<T: Configurable>(&self) -> Option<Arc<T>> {
        let cached = Arc::clone(self.inner.memo.read().get(T::KEY)?);
        cached.downcast::<T>().ok()
    }

    /// Parses `T`'s section from the current document, outside the lock.
    fn parse_section<T: Configurable>(&self) -> Result<T, ConfigSectionError> {
        let table = {
            let doc = self.inner.doc.read();
            section_table(&doc, T::KEY)?
        };
        self.inner.section_parses.fetch_add(1, Ordering::Relaxed);
        match table {
            Some(table) => T::from_table(&table),
            None => Ok(T::default()),
        }
    }

    /// Stores `value` as this generation's `T` and hands back the shared handle.
    ///
    /// Taken under the document's read lock, so a concurrent [`Self::swap_doc`]
    /// cannot land between the parse and this insert: `value` was parsed
    /// from the document that is still live when it is memoized. A swap
    /// waits for this guard, then clears the memo on its way in. When a
    /// sibling reader already filled the slot, the stored value wins so
    /// every reader of one generation shares one allocation.
    fn memoize<T: Configurable>(&self, value: T) -> Arc<T> {
        let _doc = self.inner.doc.read();
        let mut memo = self.inner.memo.write();
        if let Some(cached) = memo.get(T::KEY)
            && let Ok(shared) = Arc::clone(cached).downcast::<T>()
        {
            return shared;
        }
        let value = Arc::new(value);
        memo.insert(T::KEY, Arc::clone(&value) as Arc<dyn Any + Send + Sync>);
        value
    }

    /// Reads the live value of `T`'s section, falling back to
    /// `T::default()` when the section is absent or malformed.
    ///
    /// For a reader that has no sensible reaction to a bad file. A
    /// malformed section is a launch-time error caught by
    /// [`Self::validate`] — by the time a render frame or a tool call
    /// reads, the user has a running app and is better served by the
    /// documented default than by a blank pane. Use [`Self::get`] where
    /// the failure should surface.
    pub fn read<T: Configurable>(&self) -> Arc<T> {
        self.get::<T>().unwrap_or_else(|_| Arc::new(T::default()))
    }

    /// How many times a section has been parsed since the layer loaded.
    ///
    /// The memo's observable: a section parses once per document
    /// generation, so this counts generations seen, not reads served.
    #[doc(hidden)]
    #[must_use]
    pub fn section_parses(&self) -> u64 {
        self.inner.section_parses.load(Ordering::Relaxed)
    }

    /// Installs `doc` as the live document and retires the memo.
    ///
    /// The one way the document changes hands. Every mutation path —
    /// the reloads, the backend swap, and each `put` — ends here, so a
    /// value memoized against the previous document can never be served
    /// against the new one.
    ///
    /// The memo is cleared while the document lock is held, so no reader
    /// can miss the memo, parse the outgoing document, and re-memoize a
    /// retired value under the new generation: a reader's memo lookup
    /// needs the memo's read lock, which this guard holds throughout.
    fn swap_doc(&self, doc: DocumentMut) {
        let mut current = self.inner.doc.write();
        self.inner.memo.write().clear();
        *current = doc;
    }

    /// Writes `value` over `T`'s section and persists the document.
    ///
    /// A key the section's new value no longer declares is removed from
    /// the section's own table first: the patcher only walks keys the new
    /// value names, so without this a field dropped from a type would
    /// linger on disk while memory disagreed with it. Removal is scoped
    /// to the section, so a sibling section or an unmodelled table is
    /// never touched.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Serialize`] when the value cannot be
    /// serialized, [`ConfigError::Patch`] when the patcher cannot apply
    /// it, and [`ConfigError::Storage`] when the write fails.
    pub fn put<T: Configurable>(&self, value: &T) -> Result<(), Report<ConfigError>> {
        let serialized = toml::Value::try_from(value).change_context(ConfigError::Serialize {
            detail: format!("section [{}] did not serialize", T::KEY),
        })?;
        let toml::Value::Table(section) = serialized else {
            return Err(Report::new(ConfigError::NotATable { key: T::KEY }));
        };

        let mut doc = self.inner.doc.read().clone();
        remove_stale_keys(&mut doc, T::KEY, &section);

        let mut patcher = DocumentPatcher::new();
        // Every table a section carries is a named section and keeps header
        // form; the nested arrays it may hold are the section's own values and
        // render inline.
        //
        // Registered per *prefix*, not just for the full key: `put` hands the
        // patcher a document whose root carries `watchdog` wrapping `stall`
        // wrapping `stall.enabled`, and each level is a real section needing
        // its own header. Registering only `watchdog.stall` would leave
        // `watchdog` unregistered, and an unregistered table is by definition
        // a value — which would inline the whole subtree.
        //
        // The wrapped tree is `{watchdog: {stall: <WatchdogCfg>}}`, and
        // `WatchdogCfg` itself has a `stall` field, so the path a sub-table
        // of the section reaches is one segment longer than the section's own
        // key. Each level up to and including that leaf is registered; a
        // deeper table is a field *inside* the section and is one of its
        // values, which renders inline.
        for (depth, _) in T::KEY.split('.').enumerate() {
            let prefix: Vec<&'static str> = T::KEY.split('.').take(depth + 1).collect();
            patcher.register_section(prefix);
        }
        if let Some(entry) = T::ENTRY_KEY {
            patcher.register_array_key(entry.full_path(T::KEY), entry.field());
        }
        patcher
            .apply(&wrap_at(T::KEY, section), doc.as_table_mut())
            .change_context(PatchError::Generic)
            .change_context(ConfigError::Patch {
                detail: format!("section [{}] did not apply", T::KEY),
            })?;

        // Disk first, then memory: a failed write leaves the in-memory
        // document agreeing with what is actually on disk.
        self.inner.storage.read().write(&doc)?;
        self.swap_doc(doc);
        Ok(())
    }

    /// Reads the live value of a [`ConfigList`] section.
    ///
    /// The counterpart of [`Self::get`] for a section that is a bare
    /// array of tables. An absent list is not an error — it reads
    /// `Vec::default()`.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigSectionError::NotATable`] when a path segment is
    /// not a table, and [`ConfigSectionError::Malformed`] when an entry
    /// does not deserialize into `T`.
    pub fn get_list<T: ConfigList>(&self) -> Result<Vec<T>, ConfigSectionError> {
        let doc = self.inner.doc.read().clone();
        let mut entries = match section_arrays(&doc, T::KEY)? {
            Some(arrays) => deserialize_entries::<T>(T::KEY, arrays)?,
            None => Vec::new(),
        };
        // A renamed list also reads its legacy key. Entries are deduped by
        // the entry key with the live key's entry winning a collision, so a
        // file that has already been re-saved under the new name reads the
        // same as one still carrying both.
        if let Some(legacy) = T::LEGACY_KEY
            && let Some(arrays) = section_arrays(&doc, legacy)?
        {
            let legacy_entries = deserialize_entries::<T>(legacy, arrays)?;
            let mut merged = entries;
            for entry in legacy_entries {
                let entry_key = lookup_entry_key(&entry, T::ENTRY_KEY);
                if !merged
                    .iter()
                    .any(|live| lookup_entry_key(live, T::ENTRY_KEY) == entry_key)
                {
                    merged.push(entry);
                }
            }
            entries = merged;
        }
        if entries.is_empty() {
            return Ok(Vec::default());
        }
        Ok(entries)
    }

    /// Writes `value` over a [`ConfigList`] section and persists the
    /// document.
    ///
    /// Entries are matched by [`ConfigList::ENTRY_KEY`], so rewriting one
    /// entry leaves its siblings — and their per-entry comments —
    /// untouched.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Serialize`] when the value cannot be
    /// serialized, [`ConfigError::Patch`] when the patcher cannot apply
    /// it, and [`ConfigError::Storage`] when the write fails.
    pub fn put_list<T: ConfigList>(&self, value: &[T]) -> Result<(), Report<ConfigError>> {
        let serialized = toml::Value::try_from(value).change_context(ConfigError::Serialize {
            detail: format!("section [{}] did not serialize", T::KEY),
        })?;
        let toml::Value::Array(entries) = serialized else {
            return Err(Report::new(ConfigError::NotATable { key: T::KEY }));
        };

        let mut doc = self.inner.doc.read().clone();

        // Resolve the list's parent table, then hand the patcher a table
        // carrying the entries under the list's own leaf key.
        //
        // The array-key registry is consulted with paths relative to
        // whatever table `apply` is handed, so a nested list registers
        // the LEAF alone. Registering the root-relative path here would
        // never match, and the patcher would then coerce the array into
        // inline form — mangling the document.
        let (leaf, parent_path): (String, Vec<&str>) = match T::KEY.rsplit_once('.') {
            Some((head, leaf)) => (leaf.to_owned(), head.split('.').collect()),
            None => (T::KEY.to_owned(), Vec::new()),
        };
        let mut patcher = DocumentPatcher::new();
        patcher.register_array_key([static_leaf::<T>()], T::ENTRY_KEY);
        // A save replaces each entry it matches, so a field the user cleared
        // disappears from the file instead of surviving as a stale value.
        patcher.register_replace(
            [static_leaf::<T>()],
            T::ENTRY_FIELDS.iter().map(|f| (*f).to_owned()).collect(),
        );

        let parent = ensure_table(&mut doc, &parent_path)
            .change_context(PatchError::Generic)
            .change_context(ConfigError::Patch {
                detail: format!("section [{}] did not apply", T::KEY),
            })?;
        let mut list_value = toml::value::Table::new();
        list_value.insert(leaf.clone(), toml::Value::Array(entries));
        patcher
            .apply(&list_value, parent)
            .change_context(PatchError::Generic)
            .change_context(ConfigError::Patch {
                detail: format!("section [{}] did not apply", T::KEY),
            })?;

        // The patcher matches by entry key rather than replacing the
        // array, so an entry the caller dropped must go explicitly.
        drop_unmatched_entries(&mut doc, T::KEY, T::ENTRY_KEY, value);

        self.inner.storage.read().write(&doc)?;
        self.swap_doc(doc);
        Ok(())
    }

    /// Writes one scalar `leaf` key inside `T`'s section table, replacing
    /// any value there, and persists the document. `None` removes the key.
    ///
    /// This is the narrow write for a section that mixes a
    /// list-of-tables with scalar values — `[stream_rules]` carries
    /// `disabled_rules` beside its `[[stream_rules.entry]]` list. It must
    /// not be [`Self::put`]: a section write's stale-key removal would
    /// delete the whole entry list, which the serialized scalar section
    /// does not declare. Only the named leaf is touched; every sibling
    /// key — the list, another section's legacy values, a user's stray
    /// key — survives untouched, comments and all.
    ///
    /// The patch is handed to the section table itself — a scalar leaf's
    /// parent *is* the section — and the section is what
    /// [`ensure_table`] resolves, creating it in header form when the
    /// document carries no such table yet. The leaf's array, when one is
    /// written, needs no patcher registry: `register_array_key` is for
    /// arrays-of-tables, and an unregistered scalar array is
    /// wholesale-replaced with its decor preserved — the correct shape
    /// for a list of names.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Patch`] when the patcher cannot apply the
    /// value, and [`ConfigError::Storage`] when the write fails.
    pub fn put_section_value<T: Configurable>(
        &self,
        leaf: &str,
        value: Option<&toml::Value>,
    ) -> Result<(), Report<ConfigError>> {
        // Resolve the section's table — the leaf's parent — walking the
        // section's whole dotted key. Both parts come out of `T::KEY`, so
        // every segment is `&'static str`, as the patcher's registries
        // require.
        let (section_leaf, parent_path): (&'static str, Vec<&'static str>) =
            match T::KEY.rsplit_once('.') {
                Some((head, tail)) => (tail, head.split('.').collect()),
                None => (T::KEY, Vec::new()),
            };
        let mut section_path = parent_path.clone();
        section_path.push(section_leaf);

        let mut doc = self.inner.doc.read().clone();
        match value {
            Some(value) => {
                let section = ensure_table(&mut doc, &section_path)
                    .change_context(PatchError::Generic)
                    .change_context(ConfigError::Patch {
                        detail: format!("section [{}] did not apply", T::KEY),
                    })?;
                let mut patch = toml::value::Table::new();
                patch.insert(leaf.to_owned(), value.clone());
                DocumentPatcher::new()
                    .apply(&patch, section)
                    .change_context(PatchError::Generic)
                    .change_context(ConfigError::Patch {
                        detail: format!("section [{}] did not apply", T::KEY),
                    })?;
            }
            None => {
                // A removal against an absent section has nothing to do; a
                // present one loses only the named leaf, siblings intact.
                if let Some(section) = section_table_mut(&mut doc, &section_path) {
                    section.remove(leaf);
                }
            }
        }

        // Disk first, then memory: a failed write leaves the in-memory
        // document agreeing with what is actually on disk.
        self.inner.storage.read().write(&doc)?;
        self.swap_doc(doc);
        Ok(())
    }

    /// Walks every registered section, failing on the first malformed
    /// one in registration order.
    ///
    /// Run once at startup: a section whose table is present but does not
    /// deserialize aborts the launch naming the section, instead of
    /// surfacing as a mysterious wrong value much later. An absent
    /// section is fine — it reads its default.
    ///
    /// # Errors
    ///
    /// Returns the first [`ConfigSectionError`] a registered section
    /// reports.
    pub fn validate(&self) -> Result<(), ConfigSectionError> {
        let doc = self.inner.doc.read().clone();
        let registry = self.inner.registry.read().clone();
        validate_document(&doc, &registry)
    }

    /// Re-reads the document, validates the candidate, and only then
    /// atomically replaces the in-memory snapshot.
    ///
    /// This is the reload a live config-watch uses. [`Self::reload`]
    /// swaps unconditionally — fine for tests, wrong for a watcher: a
    /// malformed or shape-invalid edit must not blank the running
    /// program's configuration. Here the registered section checks run
    /// against the *candidate* document before the swap, so on any
    /// failure the old snapshot stays live and the error is returned.
    ///
    /// The section registry is *not* re-run or rebuilt: registration
    /// persists across reloads, and the checks are the same ones
    /// [`Self::validate`] applies at launch.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Storage`] or [`ConfigError::Malformed`]
    /// when the document cannot be re-read or parsed — including the
    /// case where the document has been deleted, which refuses rather
    /// than reloading to defaults — and [`ConfigError::Rejected`] with
    /// the first [`ConfigSectionError`] a registered section reports
    /// against the candidate.
    pub fn reload_validated(&self) -> Result<(), Report<ConfigError>> {
        let candidate = self.inner.storage.read().read_existing()?;
        let registry = self.inner.registry.read().clone();
        validate_document(&candidate, &registry).map_err(|section| {
            Report::new(ConfigError::Rejected {
                detail: section.to_string(),
            })
        })?;
        self.swap_doc(candidate);
        Ok(())
    }

    /// Re-reads the document and atomically replaces the in-memory
    /// snapshot.
    ///
    /// A reader sees either the whole old document or the whole new one,
    /// never a mix. On a parse failure the existing document is left
    /// untouched and the error returned — a typo in the file must not
    /// blank the running program's configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Storage`] or [`ConfigError::Malformed`]
    /// when the document cannot be re-read or parsed.
    pub fn reload(&self) -> Result<(), Report<ConfigError>> {
        let doc = self.inner.storage.read().read()?;
        self.swap_doc(doc);
        Ok(())
    }

    /// Points the layer at a different storage backend and re-reads from
    /// it. For tests that seed a document over an already-built layer;
    /// production never swaps the backend out from under itself.
    ///
    /// The swap and the re-read are one step on purpose: a caller that
    /// swapped and then reloaded separately could interleave with another
    /// reader and leave the snapshot describing the *previous* backend.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the new backend cannot be read.
    pub fn use_storage(
        &self,
        storage: Arc<dyn ConfigDocumentStorage>,
    ) -> Result<(), Report<ConfigError>> {
        let doc = storage.read()?;
        *self.inner.storage.write() = storage;
        self.swap_doc(doc);
        Ok(())
    }
}

/// Runs every registered section's check against `doc`.
///
/// Shared by [`ConfigLayer::validate`] (the launch snapshot) and
/// [`ConfigLayer::reload_validated`] (a live-reload candidate): an
/// absent section is fine, a present-but-malformed one fails with the
/// first error in registration order.
fn validate_document(
    doc: &DocumentMut,
    registry: &[RegisteredSection],
) -> Result<(), ConfigSectionError> {
    for section in registry {
        if let Some(table) = section_table(doc, section.key)? {
            (section.check)(&table)?;
        }
    }
    Ok(())
}

/// Resolves a section's table by its dotted key.
///
/// `Ok(None)` means the section is absent at some depth, which reads as
/// the section's default. `Err` means a segment exists but is not a
/// table — a shape disagreement between the document and the section's
/// declared key, which must not be confused with mere absence.
fn section_table(
    doc: &DocumentMut,
    key: &'static str,
) -> Result<Option<toml::Table>, ConfigSectionError> {
    let mut cursor = doc.as_table();
    for segment in key.split('.') {
        let Some(item) = cursor.get(segment) else {
            return Ok(None);
        };
        cursor = item
            .as_table()
            .ok_or_else(|| ConfigSectionError::NotATable {
                key,
                segment: segment.to_owned(),
            })?;
    }
    // `toml_edit`'s table keeps comments and key order and is a distinct
    // type from `toml`'s. Converting to the data-only shape the
    // deserializer wants drops the decor without re-parsing the file.
    let value = item_to_value(&Item::Table(cursor.clone()));
    match value {
        toml::Value::Table(table) => Ok(Some(table)),
        _ => Err(ConfigSectionError::NotATable {
            key,
            segment: key.to_owned(),
        }),
    }
}

/// Resolves a section's entries by its dotted key, for a
/// [`ConfigList`] section.
///
/// `Ok(None)` means the list is absent, which reads as empty. A segment
/// that is not a table is a shape disagreement and is reported as such.
fn section_arrays(
    doc: &DocumentMut,
    key: &'static str,
) -> Result<Option<Vec<toml::Table>>, ConfigSectionError> {
    let mut cursor = doc.as_table();
    let mut segments: Vec<&str> = key.split('.').collect();
    let Some(leaf) = segments.pop() else {
        return Ok(None);
    };
    for segment in &segments {
        let Some(item) = cursor.get(segment) else {
            return Ok(None);
        };
        cursor = item
            .as_table()
            .ok_or_else(|| ConfigSectionError::NotATable {
                key,
                segment: (*segment).to_owned(),
            })?;
    }
    let Some(item) = cursor.get(leaf) else {
        return Ok(None);
    };
    let toml::Value::Array(entries) = item_to_value(item) else {
        return Err(ConfigSectionError::NotATable {
            key,
            segment: leaf.to_owned(),
        });
    };
    let tables = entries
        .into_iter()
        .map(|entry| match entry {
            toml::Value::Table(table) => Ok(table),
            _ => Err(ConfigSectionError::NotATable {
                key,
                segment: leaf.to_owned(),
            }),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(tables))
}

/// Deserializes a list section's entries into `T`.
fn deserialize_entries<T: ConfigList>(
    key: &'static str,
    tables: Vec<toml::Table>,
) -> Result<Vec<T>, ConfigSectionError> {
    tables
        .into_iter()
        .map(|table| {
            T::deserialize(table).map_err(|err| ConfigSectionError::Malformed {
                key,
                detail: err.message().to_owned(),
            })
        })
        .collect()
}

/// Walks (creating as needed) to the table at `path` in `doc`.
///
/// A missing intermediate table is created with no decor, so the patcher
/// inserts the child in header form and no comment is stranded.
fn ensure_table<'d>(
    doc: &'d mut DocumentMut,
    path: &[&str],
) -> Result<&'d mut toml_edit::Table, PatchError> {
    let mut cursor = doc.as_table_mut();
    for segment in path {
        let entry = cursor
            .entry(segment)
            .or_insert(Item::Table(toml_edit::Table::new()));
        cursor = entry.as_table_mut().ok_or(PatchError::Generic)?;
    }
    Ok(cursor)
}

/// Resolves the mutable table at `path` in `doc`, if that shape exists.
///
/// `None` means the table is absent — there is nothing to remove — while a
/// segment that exists as a scalar or an array is a shape disagreement the
/// caller must not silently grow a table over, so it is also `None` here:
/// removal is best-effort by design, and a malformed section is the read
/// path's error to report.
fn section_table_mut<'d>(
    doc: &'d mut DocumentMut,
    path: &[&str],
) -> Option<&'d mut toml_edit::Table> {
    let mut cursor = doc.as_table_mut();
    for segment in path {
        cursor = cursor.get_mut(segment)?.as_table_mut()?;
    }
    Some(cursor)
}

/// Removes array-of-tables entries at `key` whose `entry_field` value is
/// not present in `keep`.
///
/// Not redundant with the patcher, despite the overlap. The patcher's
/// `mark_matched_entries` treats an entry carrying *no* key field as a match
/// and keeps it; a hand-written entry with a blank `name` would therefore
/// survive every save and accumulate. This pass removes it, which is why it
/// runs after the patcher rather than instead of it.
///
/// The keyed case — an entry whose key the caller dropped — is already the
/// patcher's job (`remove_unmatched_entries`), and this agrees with it; only
/// the keyless case is a genuine second policy.
fn drop_unmatched_entries<T: ConfigList>(
    doc: &mut DocumentMut,
    key: &str,
    entry_field: &str,
    keep: &[T],
) {
    let wanted: Vec<toml::Value> = keep
        .iter()
        .filter_map(|entry| toml::Value::try_from(entry).ok())
        .filter_map(|entry| {
            let table = entry.as_table()?;
            table.get(entry_field).cloned()
        })
        .collect();
    let Some((head, leaf)) = key.rsplit_once('.') else {
        return;
    };
    let Some(parent) = resolve_table_mut(doc.as_table_mut(), &head.split('.').collect::<Vec<_>>())
    else {
        return;
    };
    let Some(Item::ArrayOfTables(array)) = parent.get_mut(leaf) else {
        return;
    };
    array.retain(|entry| {
        entry
            .get(entry_field)
            .is_some_and(|value| wanted.iter().any(|want| item_to_value(value) == *want))
    });
}

/// Converts a `toml_edit` item into the data-only `toml` value.
///
/// Written out by hand rather than routed through a second TOML parse:
/// this runs on every read, including the render path's per-frame reads.
/// `toml_edit` 0.22 offers no conversion of its own — its `serde` feature
/// is deserialization-only.
fn item_to_value(item: &Item) -> toml::Value {
    match item {
        Item::None => toml::Value::Table(toml::value::Table::new()),
        Item::Value(value) => value_to_data(value),
        Item::Table(table) => toml::Value::Table(
            table
                .iter()
                .map(|(key, child)| (key.to_owned(), item_to_value(child)))
                .collect(),
        ),
        Item::ArrayOfTables(array) => {
            let entries: Vec<toml::Value> = array
                .iter()
                .map(|table| item_to_value(&Item::Table(table.clone())))
                .collect();
            toml::Value::Array(entries)
        }
    }
}

/// Converts a single `toml_edit` scalar/inline value, preserving its
/// value and dropping only the surrounding decor.
fn value_to_data(value: &toml_edit::Value) -> toml::Value {
    match value {
        toml_edit::Value::String(inner) => toml::Value::String(inner.value().clone()),
        toml_edit::Value::Integer(inner) => toml::Value::Integer(*inner.value()),
        toml_edit::Value::Float(inner) => toml::Value::Float(*inner.value()),
        toml_edit::Value::Boolean(inner) => toml::Value::Boolean(*inner.value()),
        toml_edit::Value::Datetime(inner) => toml::Value::Datetime(*inner.value()),
        toml_edit::Value::Array(inner) => {
            let entries: Vec<toml::Value> = inner.iter().map(value_to_data).collect();
            toml::Value::Array(entries)
        }
        toml_edit::Value::InlineTable(inner) => toml::Value::Table(
            inner
                .iter()
                .map(|(key, child)| (key.to_owned(), value_to_data(child)))
                .collect(),
        ),
    }
}

/// Nests `section` under `key`'s dotted path, producing the wrapper the
/// patcher applies at the document root.
///
/// Applying at the root rather than at a resolved parent table is what
/// lets the patcher's registry keep using document-root-relative paths,
/// and the patcher creates any missing intermediate table itself — with
/// no decor, so a newly created umbrella is bare.
fn wrap_at(key: &str, section: toml::value::Table) -> toml::value::Table {
    key.split('.')
        .rev()
        .fold(toml::Value::Table(section), |inner, segment| {
            let mut table = toml::value::Table::new();
            table.insert(segment.to_owned(), inner);
            toml::Value::Table(table)
        })
        .try_into()
        .unwrap_or_else(|_| toml::value::Table::new())
}

/// Removes keys under `key` that the section's new value no longer
/// declares, leaving every other key of that table alone.
fn remove_stale_keys(doc: &mut DocumentMut, key: &str, new_section: &toml::value::Table) {
    let segments: Vec<&str> = key.split('.').collect();
    let Some((leaf, parents)) = segments.split_last() else {
        return;
    };
    let Some(table) = resolve_table_mut(doc.as_table_mut(), parents) else {
        return;
    };
    let Some(Item::Table(existing)) = table.get_mut(leaf) else {
        return;
    };
    let stale: Vec<String> = existing
        .iter()
        .map(|(name, _)| name.to_owned())
        .filter(|name| !new_section.contains_key(name))
        .collect();
    for name in stale {
        existing.remove(&name);
    }
}

/// Walks (creating as needed) to the table at `segments`.
///
/// The created tables carry no decor, so an umbrella jinn creates is
/// bare rather than borrowing a comment that belonged to a different key.
fn resolve_table_mut<'t>(root: &'t mut Table, segments: &[&str]) -> Option<&'t mut Table> {
    let mut cursor = root;
    for segment in segments {
        let entry = cursor
            .entry(segment)
            .or_insert_with(|| Item::Table(Table::new()));
        cursor = entry.as_table_mut()?;
    }
    Some(cursor)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::configurable::EntryKey;

    /// A prefixed scratch directory, removed when the binding drops.
    ///
    /// `jinn-testutil` cannot be a dev-dependency here: it depends on
    /// `jinn-slices`, which depends on this crate, so the one test that
    /// needs a directory builds it the way the wrapper would — with the
    /// `jinn-test-` head every test directory carries, so residue is
    /// greppable and the post-suite residue check sees it.
    fn tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("jinn-test-")
            .tempdir()
            .expect("temp dir")
    }

    /// A section under an umbrella, with a scalar and a nested sub-table.
    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct WatchdogCfg {
        #[serde(default)]
        timeout_secs: u32,
        #[serde(default)]
        stall: StallCfg,
    }

    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct StallCfg {
        #[serde(default)]
        enabled: bool,
    }

    impl Configurable for WatchdogCfg {
        const KEY: &'static str = "watchdog.stall";
    }

    /// A section whose value has a default the type supplies and a partial
    /// document must not clobber.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct WebSearchCfg {
        #[serde(default = "default_engine")]
        engine: Option<String>,
        #[serde(default)]
        max_results: u32,
    }

    // Named for its serde `default = "..."` role, which must return the
    // same shape the field declares.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "a serde default fn returns the field's declared Option shape"
    )]
    fn default_engine() -> Option<String> {
        Some("exa".to_owned())
    }

    impl Default for WebSearchCfg {
        fn default() -> Self {
            Self {
                engine: default_engine(),
                max_results: 0,
            }
        }
    }

    impl Configurable for WebSearchCfg {
        const KEY: &'static str = "provider.web_search";
    }

    /// One entry of the lifecycle list.
    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct LifecycleEntry {
        #[serde(default)]
        name: String,
        #[serde(default)]
        setup: String,
    }

    impl ConfigList for LifecycleEntry {
        const KEY: &'static str = "session_lifecycle.script";
        const ENTRY_KEY: &'static str = "name";
        const ENTRY_FIELDS: &'static [&'static str] = &["name", "setup"];
    }

    /// One entry of the renamed list, which still reads its old key.
    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct RenamedEntry {
        #[serde(default)]
        name: String,
    }

    impl ConfigList for RenamedEntry {
        const KEY: &'static str = "bot.entry";
        const LEGACY_KEY: Option<&'static str> = Some("attendant.entry");
        const ENTRY_KEY: &'static str = "name";
        const ENTRY_FIELDS: &'static [&'static str] = &["name"];
    }

    /// A section whose list is nested below its own key.
    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct AutoPruneCfg {
        #[serde(default)]
        threshold: u32,
        #[serde(default)]
        regex: RegexCfg,
    }

    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct RegexCfg {
        #[serde(default)]
        enabled: bool,
        #[serde(default)]
        rules: Vec<RuleCfg>,
    }

    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct RuleCfg {
        #[serde(default)]
        pattern: String,
        #[serde(default)]
        keep_last: u32,
    }

    impl Configurable for AutoPruneCfg {
        const KEY: &'static str = "context_curation.auto_prune";
        const ENTRY_KEY: Option<EntryKey> = Some(EntryKey::new("regex.rules", "pattern"));
    }

    /// One entry of the project list, the layer's list-of-tables section.
    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct ProjectEntry {
        #[serde(default)]
        name: String,
    }

    impl ConfigList for ProjectEntry {
        const KEY: &'static str = "project.entry";
        const ENTRY_KEY: &'static str = "name";
        const ENTRY_FIELDS: &'static [&'static str] = &["name"];
    }

    fn doc(body: &str) -> DocumentMut {
        body.parse::<DocumentMut>().expect("test document parses")
    }

    fn layer(body: &str) -> (ConfigLayer, Arc<InMemoryConfigStorage>) {
        let storage = Arc::new(InMemoryConfigStorage::new(doc(body)));
        let layer = ConfigLayer::load(storage.clone()).expect("layer loads");
        (layer, storage)
    }

    /// Fails when `body` carries a root-level table header named `name`.
    ///
    /// The lookup that walks a list's parent path creates the tables it
    /// passes through, so a mis-split key silently grows a table at the
    /// document root. That is invisible in a value assertion and obvious in
    /// the text, which is why this checks the text.
    fn assert_no_root_table(body: &str, name: &str) {
        let header = format!("[{name}]");
        assert!(
            !body.lines().any(|line| line.trim() == header),
            "a root-level table named {name} appeared:\n{body}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn get_reads_present_table() {
        // Given a layer over a document carrying the section.
        let (layer, _storage) = layer("[watchdog.stall]\ntimeout_secs = 300\n");

        // When reading the section.
        let value = layer.get::<WatchdogCfg>().expect("section reads");

        // Then the value comes from the document.
        assert_eq!(value.timeout_secs, 300);
    }

    #[rstest::rstest]
    #[test]
    fn get_absent_section_reads_default() {
        // Given a layer over a document with no such section.
        let (layer, _storage) = layer("[other]\nkey = 1\n");

        // When reading the absent section.
        let value = layer.get::<WatchdogCfg>().expect("absence is not an error");

        // Then it reads the type's default.
        assert_eq!(&*value, &WatchdogCfg::default());
    }

    #[rstest::rstest]
    #[test]
    fn get_partial_section_keeps_defaults() {
        // Given a document carrying only one key of a section whose type
        // supplies a default for another.
        let (layer, _storage) = layer("[provider.web_search]\nmax_results = 5\n");

        // When reading the section.
        let value = layer.get::<WebSearchCfg>().expect("section reads");

        // Then the omitted key kept the type's default.
        assert_eq!(value.max_results, 5);
        assert_eq!(
            value.engine,
            Some("exa".to_owned()),
            "the key the document omitted kept its Default"
        );
    }

    #[rstest::rstest]
    #[test]
    fn get_malformed_section_names_section() {
        // Given a section table whose key has the wrong type.
        let (layer, _storage) = layer("[watchdog.stall]\ntimeout_secs = \"soon\"\n");

        // When reading the section.
        let result = layer.get::<WatchdogCfg>();

        // Then the failure names the section.
        assert!(matches!(
            result,
            Err(ConfigSectionError::Malformed { key, .. }) if key == "watchdog.stall"
        ));
    }

    #[rstest::rstest]
    #[test]
    fn get_non_table_segment_names_section() {
        // Given a document whose umbrella segment is a scalar, not a table.
        let (layer, _storage) = layer("watchdog = 7\n");

        // When reading the section under that umbrella.
        let result = layer.get::<WatchdogCfg>();

        // Then the read fails rather than silently defaulting.
        assert!(result.is_err(), "a non-table umbrella is a shape error");
    }

    #[rstest::rstest]
    #[test]
    fn put_writes_the_section_under_its_umbrella() {
        // Given a layer over a document with no such section.
        let (layer, _storage) = layer("");

        // When writing the section.
        let value = WatchdogCfg {
            timeout_secs: 42,
            stall: StallCfg { enabled: true },
        };
        layer.put(&value).expect("section writes");

        // Then the value is readable back through the layer.
        let read = layer.get::<WatchdogCfg>().expect("section reads");
        assert_eq!(&*read, &value);
    }

    #[rstest::rstest]
    #[test]
    fn put_preserves_comments() {
        // Given a document whose untouched sibling key carries a comment.
        let (layer, storage) =
            layer("# a note the user wrote\nother_key = 1\n[watchdog.stall]\ntimeout_secs = 1\n");

        // When writing the section.
        layer
            .put(&WatchdogCfg {
                timeout_secs: 99,
                stall: StallCfg::default(),
            })
            .expect("section writes");

        // Then the comment survives the write.
        let text = storage.text();
        assert!(
            text.contains("# a note the user wrote"),
            "comment lost:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn put_preserves_unmodelled_tables() {
        // Given a document carrying a table this layer knows nothing about.
        let (layer, storage) = layer("[browser]\nheadless = true\n");

        // When writing an unrelated section.
        layer
            .put(&WatchdogCfg {
                timeout_secs: 7,
                stall: StallCfg::default(),
            })
            .expect("section writes");

        // Then the unmodelled table is untouched.
        let text = storage.text();
        assert!(text.contains("[browser]"), "unmodelled table lost:\n{text}");
        assert!(
            text.contains("headless = true"),
            "unmodelled key lost:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn put_preserves_sibling_sections() {
        // Given a document carrying a section under a sibling umbrella.
        let (layer, storage) = layer("[context_curation.compaction]\nthreshold = 0.7\n");

        // When writing a different umbrella's section.
        layer
            .put(&WatchdogCfg {
                timeout_secs: 7,
                stall: StallCfg::default(),
            })
            .expect("section writes");

        // Then the sibling section keeps its value.
        let text = storage.text();
        assert!(
            text.contains("[context_curation.compaction]"),
            "sibling section lost:\n{text}"
        );
        assert!(
            text.contains("threshold = 0.7"),
            "sibling value lost:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn repeated_put_is_byte_identical() {
        // Given a layer holding a written section.
        let (layer, storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");
        let value = WatchdogCfg {
            timeout_secs: 55,
            stall: StallCfg { enabled: true },
        };
        layer.put(&value).expect("first write");

        // When writing the same value again.
        let after_first = storage.text();
        layer.put(&value).expect("second write");

        // Then the second write changed nothing.
        assert_eq!(
            storage.text(),
            after_first,
            "a no-change write must be a no-op on the bytes"
        );
    }

    #[rstest::rstest]
    #[test]
    fn put_removes_a_key_the_section_no_longer_declares() {
        // Given a section table carrying a key the value does not declare.
        let (layer, storage) =
            layer("[watchdog.stall]\ntimeout_secs = 1\nretired_setting = true\n");

        // When writing the section without that key.
        layer
            .put(&WatchdogCfg {
                timeout_secs: 2,
                stall: StallCfg::default(),
            })
            .expect("section writes");

        // Then the undeclared key is gone rather than lingering stale.
        let text = storage.text();
        assert!(
            !text.contains("retired_setting"),
            "a dropped key must not linger:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn repeated_put_list_does_not_accumulate_keyless_entries() {
        // Given a document carrying a hand-written entry with no `name` at
        // all — the shape a user editing the file by hand can leave behind.
        let (layer, storage) =
            layer("[[session_lifecycle.script]]\n# the user's own entry\nsetup = \"mine\"\n");

        // When the same keyed list is saved three times.
        let value = [LifecycleEntry {
            name: "alpha".to_owned(),
            setup: "one".to_owned(),
        }];
        for _ in 0..3 {
            layer
                .put_list::<LifecycleEntry>(&value)
                .expect("list writes");
        }

        // Then the keyless entry is gone rather than accumulating one copy
        // per save.
        let text = storage.text();
        assert!(
            !text.contains("mine"),
            "a keyless entry survived repeated saves:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn put_matches_list_entries_by_key_field() {
        // Given a list with two commented entries.
        let (layer, storage) = layer(
            "[[session_lifecycle.script]]\n# the first\nname = \"alpha\"\nsetup = \"one\"\n\n[[session_lifecycle.script]]\n# the second\nname = \"beta\"\nsetup = \"two\"\n",
        );

        // When writing the list back with only the first entry's field changed.
        layer
            .put_list::<LifecycleEntry>(&[
                LifecycleEntry {
                    name: "alpha".to_owned(),
                    setup: "one-changed".to_owned(),
                },
                LifecycleEntry {
                    name: "beta".to_owned(),
                    setup: "two".to_owned(),
                },
            ])
            .expect("list writes");

        // Then both entries' comments and the untouched value survive.
        let text = storage.text();
        assert!(text.contains("# the first"), "entry comment lost:\n{text}");
        assert!(text.contains("# the second"), "entry comment lost:\n{text}");
        assert!(
            text.contains("setup = \"one-changed\""),
            "edit lost:\n{text}"
        );
        assert!(text.contains("setup = \"two\""), "sibling lost:\n{text}");
    }

    #[rstest::rstest]
    #[test]
    fn put_registers_a_nested_list_under_the_section_key() {
        // Given a document whose section holds a nested list of rules.
        let (layer, _storage) = layer(
            "[[context_curation.auto_prune.regex.rules]]\n# keep foo\npattern = \"foo\"\nkeep_last = 1\n",
        );

        // When writing the section back.
        layer
            .put(&AutoPruneCfg {
                threshold: 10,
                regex: RegexCfg {
                    enabled: true,
                    rules: vec![RuleCfg {
                        pattern: "foo".to_owned(),
                        keep_last: 8,
                    }],
                },
            })
            .expect("section writes");

        // Then the nested entry was updated in place, comment intact.
        let text = layer.document_text();
        assert!(text.contains("# keep foo"), "entry comment lost:\n{text}");
        assert!(text.contains("keep_last = 8"), "edit lost:\n{text}");
    }

    #[rstest::rstest]
    #[test]
    fn put_replaces_a_nested_inline_list_whole() {
        // Given a document whose entry holds an inline list of policy rules.
        let (layer, storage) = layer(
            "[[session_lifecycle.script]]\nname = \"alpha\"\n# the policy\nsetup = \"one\"\n",
        );

        // When writing the section.
        layer
            .put_list::<LifecycleEntry>(&[LifecycleEntry {
                name: "alpha".to_owned(),
                setup: "one".to_owned(),
            }])
            .expect("section writes");

        // Then the document still parses and reads back.
        let text = storage.text();
        let read = layer.get_list::<LifecycleEntry>().expect("section reads");
        assert_eq!(read.len(), 1, "the entry survived the rewrite:\n{text}");
    }

    #[rstest::rstest]
    #[case::no_umbrella_at_all("")]
    #[case::umbrella_with_other_keys("[bot]\nbehaviour = \"reset\"\n")]
    #[case::umbrella_with_an_empty_list("[bot]\nentry = []\n")]
    #[case::umbrella_with_an_inline_array("[bot]\nentry = [{ name = \"old\" }]\n")]
    #[case::umbrella_with_the_list_in_header_form("[[bot.entry]]\nname = \"old\"\n")]
    fn put_list_never_creates_a_root_table_named_after_its_leaf(#[case] body: &str) {
        // Given a layer over a document in each shape the umbrella might
        // already be in.
        let (layer, storage) = layer(body);

        // When a list under that umbrella is written back.
        layer
            .put_list::<ProjectEntry>(&[ProjectEntry {
                name: "alpha".to_owned(),
            }])
            .expect("list writes");

        // Then the leaf's own name never becomes a table at the root.
        assert_no_root_table(&storage.text(), "entry");
    }

    #[rstest::rstest]
    #[case::no_umbrella_at_all("")]
    #[case::umbrella_with_the_list_in_header_form("[[session_lifecycle.script]]\nname = \"old\"\n")]
    fn put_list_does_not_leak_a_differently_named_leaf(#[case] body: &str) {
        // Given a layer over a document with no umbrella, and over one
        // whose umbrella already carries the list.
        let (layer, storage) = layer(body);

        // When a list under that umbrella is written back.
        layer
            .put_list::<LifecycleEntry>(&[LifecycleEntry {
                name: "alpha".to_owned(),
                setup: "one".to_owned(),
            }])
            .expect("list writes");

        // Then this list's leaf name does not become a root table either.
        //
        // The fix is a property of the key split, not of any one leaf
        // name, so a second leaf is what shows it generalizes.
        assert_no_root_table(&storage.text(), "script");
    }

    #[rstest::rstest]
    #[test]
    fn put_list_under_an_umbrella_preserves_surrounding_document() {
        // Given a document whose list lives under an umbrella, beside a
        // sibling entry carrying a user comment.
        let (layer, storage) = layer(
            "# existing\n[[project.entry]]\nname = \"alpha\"\n\n[[tools.bash_command_policy]]\npattern = \"rm -rf\"\n",
        );

        // When the list under the umbrella is written back.
        layer
            .put_list::<ProjectEntry>(&[ProjectEntry {
                name: "alpha".to_owned(),
            }])
            .expect("list writes");

        // Then the sibling array-of-tables and its comment are untouched.
        let text = storage.text();
        assert!(text.contains("# existing"), "comment lost:\n{text}");
        assert!(
            text.contains("pattern = \"rm -rf\""),
            "sibling list lost:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn get_list_reads_a_renamed_lists_legacy_key() {
        // Given a document whose list is written at the pre-rename key.
        let (layer, _storage) = layer("[[attendant.entry]]\nname = \"old\"\n");

        // When the renamed list reads.
        let entries = layer.get_list::<RenamedEntry>().expect("list reads");

        // Then the legacy entry is returned.
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "old");
    }

    #[rstest::rstest]
    #[test]
    fn get_list_merges_legacy_entries_after_the_live_key() {
        // Given a document carrying entries at both keys, sharing a name.
        let (layer, _storage) =
            layer("[[bot.entry]]\nname = \"new\"\n\n[[attendant.entry]]\nname = \"old\"\n");

        // When the renamed list reads.
        let entries = layer.get_list::<RenamedEntry>().expect("list reads");

        // Then both are returned, live key first — so a caller identifying
        // entries by name sees the live key's entry.
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["new", "old"]
        );
    }

    #[rstest::rstest]
    #[test]
    fn put_list_writes_only_the_live_key_of_a_renamed_list() {
        // Given a document whose list lives at the legacy key.
        let (layer, storage) = layer("[[attendant.entry]]\nname = \"old\"\n");

        // When the list is saved.
        layer
            .put_list::<RenamedEntry>(&[RenamedEntry {
                name: "updated".to_owned(),
            }])
            .expect("list writes");

        // Then the write lands at the live key and the legacy key is left
        // for the user to retire.
        let text = storage.text();
        assert!(text.contains("[[bot.entry]]"), "live key missing:\n{text}");
        assert!(
            text.contains("[[attendant.entry]]"),
            "the user's legacy key must not be rewritten:\n{text}"
        );
    }

    /// A section that is a scalar beside a list-of-tables — the shape
    /// `put_section_value` exists for, where a whole-section write would
    /// delete the list the scalar's type does not declare. The section's
    /// own key is the table the scalars live in, and the list hangs under
    /// it as `[section.entry]`, mirroring `[stream_rules]` and
    /// `[[stream_rules.entry]]`.
    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct ScalarBesideListCfg {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        names: Vec<String>,
    }

    impl Configurable for ScalarBesideListCfg {
        const KEY: &'static str = "mixed";
    }

    /// The list-of-tables sharing `ScalarBesideListCfg`'s table.
    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct MixedEntry {
        #[serde(default)]
        name: String,
    }

    impl ConfigList for MixedEntry {
        const KEY: &'static str = "mixed.entry";
        const ENTRY_KEY: &'static str = "name";
        const ENTRY_FIELDS: &'static [&'static str] = &["name"];
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_writes_the_leaf_beside_an_untouched_list() {
        // Given a section whose table carries a list of entries and a
        // comment the user wrote above its header.
        let (layer, storage) = layer(
            "# the user's header comment\n[[mixed.entry]]\nname = \"alpha\"\n\n[mixed]\nmax = 3\n",
        );

        // When one scalar leaf is written into the section.
        let names = toml::Value::Array(vec![toml::Value::String("alpha".to_owned())]);
        layer
            .put_section_value::<ScalarBesideListCfg>("names", Some(&names))
            .expect("leaf writes");

        // Then the leaf is inside the `[mixed]` table — not a new root
        // table — and the entry list, its comment, and the sibling scalar
        // all survive.
        let text = storage.text();
        let read: Vec<MixedEntry> = layer.get_list().expect("list reads");
        assert_eq!(read.len(), 1, "entry list disturbed:\n{text}");
        assert_eq!(read[0].name, "alpha");
        assert!(text.contains("max = 3"), "sibling key lost:\n{text}");
        assert!(
            text.contains("# the user's header comment"),
            "comment lost:\n{text}"
        );
        assert!(
            text.contains("names = [\"alpha\"]"),
            "leaf not written:\n{text}"
        );
        assert_no_root_table(&text, "names");
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_creates_the_section_when_absent() {
        // Given a document with no such section.
        let (layer, storage) = layer("[other]\nkey = 1\n");

        // When the leaf is written.
        let names = toml::Value::Array(vec![toml::Value::String("x".to_owned())]);
        layer
            .put_section_value::<ScalarBesideListCfg>("names", Some(&names))
            .expect("leaf writes");

        // Then the section appeared in header form, holding the leaf.
        let text = storage.text();
        assert!(text.contains("[mixed]"), "no header-form section:\n{text}");
        assert!(
            text.contains("names = [\"x\"]"),
            "leaf not written:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_replaces_an_existing_leaf_value() {
        // Given a section already carrying the leaf.
        let (layer, _storage) = layer("[mixed]\nnames = [\"old\"]\n");

        // When a new value is written over it.
        let names = toml::Value::Array(vec![
            toml::Value::String("a".to_owned()),
            toml::Value::String("b".to_owned()),
        ]);
        layer
            .put_section_value::<ScalarBesideListCfg>("names", Some(&names))
            .expect("leaf writes");

        // Then the read sees exactly the new value.
        let read = layer.get::<ScalarBesideListCfg>().expect("section reads");
        assert_eq!(read.names, vec!["a".to_owned(), "b".to_owned()]);
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_preserves_a_comment_above_the_leaf() {
        // Given a section whose leaf carries a comment above it.
        let (layer, storage) = layer("# why these are off\nnames = [\"old\"]\n");

        // When the leaf is rewritten.
        let names = toml::Value::Array(vec![toml::Value::String("new".to_owned())]);
        layer
            .put_section_value::<ScalarBesideListCfg>("names", Some(&names))
            .expect("leaf writes");

        // Then the comment survives the wholesale value replace.
        let text = storage.text();
        assert!(
            text.contains("# why these are off"),
            "comment above the leaf lost:\n{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_removal_deletes_only_the_named_leaf() {
        // Given a section carrying the leaf beside a sibling key.
        let (layer, storage) = layer("[mixed]\nnames = [\"old\"]\nmax = 3\n");

        // When the leaf is removed.
        layer
            .put_section_value::<ScalarBesideListCfg>("names", None)
            .expect("leaf removes");

        // Then only the leaf is gone; the sibling stays.
        let text = storage.text();
        assert!(!text.contains("names"), "leaf lingered:\n{text}");
        assert!(text.contains("max = 3"), "sibling key lost:\n{text}");
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_removal_on_an_absent_section_writes_nothing() {
        // Given a document with no such section at all.
        let (layer, storage) = layer("[other]\nkey = 1\n");

        // When the leaf is removed.
        layer
            .put_section_value::<ScalarBesideListCfg>("names", None)
            .expect("leaf removes");

        // Then the document is untouched: there was nothing to remove, and
        // no empty section table appears.
        let text = storage.text();
        assert_eq!(text, "[other]\nkey = 1\n", "absent removal wrote:\n{text}");
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_writes_are_visible_through_the_live_layer() {
        // Given a layer over an empty document.
        let (layer, _storage) = layer("");

        // When the leaf is written.
        let names = toml::Value::Array(vec![toml::Value::String("x".to_owned())]);
        layer
            .put_section_value::<ScalarBesideListCfg>("names", Some(&names))
            .expect("leaf writes");

        // Then a read through the same handle sees it without a reload.
        let read = layer.get::<ScalarBesideListCfg>().expect("section reads");
        assert_eq!(read.names, vec!["x".to_owned()]);
    }

    #[rstest::rstest]
    #[test]
    fn reload_picks_up_external_edit() {
        // Given a layer whose backing document is edited behind its back.
        let (layer, storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");

        // When the document changes and the layer reloads.
        storage
            .write(&doc("[watchdog.stall]\ntimeout_secs = 123\n"))
            .expect("external write");
        layer.reload().expect("reload succeeds");

        // Then the next read sees the edit.
        let value = layer.get::<WatchdogCfg>().expect("section reads");
        assert_eq!(value.timeout_secs, 123, "reload observed the edit");
    }

    #[rstest::rstest]
    #[test]
    fn reload_leaves_the_snapshot_intact_on_a_parse_failure() {
        // Given a layer holding a good document.
        let (layer, storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");

        // When the backing store starts handing back unparseable bytes.
        storage.set_broken(true);
        let result = layer.reload();

        // Then the reload reports failure.
        assert!(result.is_err(), "a malformed document fails the reload");

        // And the layer still holds the last good snapshot.
        let value = layer.get::<WatchdogCfg>().expect("section still reads");
        assert_eq!(
            value.timeout_secs, 1,
            "a failed reload must not blank the running snapshot"
        );
    }

    #[rstest::rstest]
    #[test]
    fn reload_is_atomic_to_readers() {
        // Given a layer over a document.
        let (layer, _storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");

        // When a reader reads while a reload swaps the document.
        let reader = layer.clone();
        let observed = std::thread::spawn(move || {
            (0..200)
                .filter_map(|_| reader.get::<WatchdogCfg>().ok())
                .map(|value| value.timeout_secs)
                .collect::<Vec<_>>()
        });
        layer.reload().expect("reload succeeds");
        let values = observed.join().expect("reader thread finished");

        // Then every read saw a whole snapshot, never a partial one.
        assert!(
            values.iter().all(|timeout| *timeout == 1),
            "a reader observed a mixed snapshot: {values:?}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn reload_validated_picks_up_a_valid_edit() {
        // Given a layer with a registered section whose backing document
        // is edited behind its back to a still-valid value.
        let (layer, storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");
        layer.register::<WatchdogCfg>();
        storage
            .write(&doc("[watchdog.stall]\ntimeout_secs = 321\n"))
            .expect("external write");

        // When reloading through the validated path.
        layer.reload_validated().expect("candidate validates");

        // Then the next read sees the edit.
        let value = layer.get::<WatchdogCfg>().expect("section reads");
        assert_eq!(
            value.timeout_secs, 321,
            "validated reload observed the edit"
        );
    }

    #[rstest::rstest]
    #[test]
    fn reload_validated_leaves_the_snapshot_intact_when_a_section_fails_validation() {
        // Given a layer with a registered section whose backing document
        // is edited to a shape the section rejects.
        let (layer, storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");
        layer.register::<WatchdogCfg>();
        storage
            .write(&doc("[watchdog.stall]\ntimeout_secs = \"soon\"\n"))
            .expect("external write");

        // When reloading through the validated path.
        let result = layer.reload_validated();

        // Then the reload reports failure.
        assert!(
            result.is_err(),
            "a validation-refused edit fails the reload"
        );

        // And the layer still holds the last good snapshot.
        let value = layer.get::<WatchdogCfg>().expect("section still reads");
        assert_eq!(
            value.timeout_secs, 1,
            "a refused candidate must not blank the running snapshot"
        );
    }

    #[rstest::rstest]
    #[test]
    fn reload_validated_reports_a_rejected_candidate_as_rejected_not_malformed() {
        // Given a layer with a registered section whose backing document
        // is edited to a shape the section rejects.
        let (layer, storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");
        layer.register::<WatchdogCfg>();
        storage
            .write(&doc("[watchdog.stall]\ntimeout_secs = \"soon\"\n"))
            .expect("external write");

        // When reloading through the validated path.
        let error = layer
            .reload_validated()
            .expect_err("a validation-refused edit fails the reload");

        // Then the refusal is a semantic rejection — the document parsed,
        // its values did not agree — not a TOML parse failure.
        let rejection = error.downcast_ref::<ConfigError>().expect("config error");
        assert!(
            matches!(rejection, ConfigError::Rejected { detail } if detail.contains("watchdog.stall")),
            "expected Rejected naming the section, got: {rejection}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn reload_validated_ignores_an_unregistered_section() {
        // Given a layer whose registry does not cover the section the
        // candidate adds.
        let (layer, storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");
        layer.register::<WatchdogCfg>();
        storage
            .write(&doc("[other]\nkey = \"arbitrary\"\n"))
            .expect("external write");

        // When reloading through the validated path.
        let result = layer.reload_validated();

        // Then the swap lands — registration is what opts a section in.
        assert!(result.is_ok(), "an unregistered section is not a refusal");
        // And the candidate dropped the registered section, so it now
        // reads its default: absence is a default, not a refusal.
        let value = layer.get::<WatchdogCfg>().expect("section still reads");
        assert_eq!(value.timeout_secs, 0);
    }

    #[rstest::rstest]
    #[test]
    fn reload_validated_refuses_when_the_document_is_deleted() {
        // Given a layer whose filesystem-backed document exists, holding
        // a live value.
        let temp = tempdir();
        let path = temp.path().join("jinn.toml");
        std::fs::write(&path, "[watchdog.stall]\ntimeout_secs = 7\n").expect("seed the document");
        let storage: Arc<dyn ConfigDocumentStorage> = Arc::new(FilesystemConfigStorage::new(
            MarkedPathBuf::<Absolute>::new(&path).expect("absolute path"),
        ));
        let layer = ConfigLayer::load(storage).expect("layer loads");
        layer.register::<WatchdogCfg>();

        // When the document is deleted and a reload is attempted.
        std::fs::remove_file(&path).expect("delete");
        let result = layer.reload_validated();

        // Then the reload is refused, not swapped to an empty document.
        assert!(
            result.is_err(),
            "a deleted document must refuse, not reload to defaults"
        );

        // And the layer still holds the last good snapshot.
        let value = layer.get::<WatchdogCfg>().expect("section still reads");
        assert_eq!(
            value.timeout_secs, 7,
            "the deleted file's absence must not blank the running snapshot"
        );
    }

    #[rstest::rstest]
    #[test]
    fn validate_rejects_a_malformed_registered_section() {
        // Given a registered section whose document table is malformed.
        let (layer, _storage) = layer("[watchdog.stall]\ntimeout_secs = \"soon\"\n");
        layer.register::<WatchdogCfg>();

        // When validating.
        let result = layer.validate();

        // Then it fails naming the section.
        assert!(matches!(
            result,
            Err(ConfigSectionError::Malformed { key, .. }) if key == "watchdog.stall"
        ));
    }

    #[rstest::rstest]
    #[test]
    fn validate_accepts_an_absent_registered_section() {
        // Given a registered section the document does not carry.
        let (layer, _storage) = layer("[other]\nkey = 1\n");
        layer.register::<WatchdogCfg>();

        // When validating.
        let result = layer.validate();

        // Then absence is fine — a section need not be written to exist.
        assert!(result.is_ok(), "an absent section validates clean");
    }

    #[rstest::rstest]
    #[test]
    fn validate_skips_an_unregistered_section() {
        // Given a malformed section that nobody registered.
        let (layer, _storage) = layer("[watchdog.stall]\ntimeout_secs = \"soon\"\n");

        // When validating a registry that does not include it.
        let result = layer.validate();

        // Then validation passes — registration is what opts a section in.
        assert!(result.is_ok(), "an unregistered section is not validated");
    }

    /// A raw check rejecting the configuration whenever the stall section
    /// is enabled — a stand-in for a cross-section rule that reads a
    /// value out of an umbrella's child table.
    fn stall_enabled_rejects(table: &toml::Table) -> Result<(), ConfigSectionError> {
        let cfg = WatchdogCfg::from_table(table)?;
        if cfg.stall.enabled {
            return Err(ConfigSectionError::Invalid {
                key: WatchdogCfg::KEY,
                detail: "the stall must stay disabled".to_owned(),
            });
        }
        Ok(())
    }

    #[rstest::rstest]
    #[test]
    fn validate_runs_a_raw_check_registered_under_an_umbrella() {
        // Given a document whose child section trips a raw check.
        let (layer, _storage) = layer("[watchdog.stall]\nenabled = true\n");
        layer.register_raw_check("watchdog", Arc::new(stall_enabled_rejects));

        // When validating.
        let result = layer.validate();

        // Then the raw check rejects the configuration with Invalid.
        assert!(matches!(
            result,
            Err(ConfigSectionError::Invalid { key, .. }) if key == "watchdog.stall"
        ));
    }

    #[rstest::rstest]
    #[test]
    fn validate_skips_a_raw_check_whose_key_is_absent() {
        // Given a document that does not carry the raw check's umbrella.
        let (layer, _storage) = layer("[other]\nkey = 1\n");
        layer.register_raw_check("watchdog", Arc::new(stall_enabled_rejects));

        // When validating.
        let result = layer.validate();

        // Then absence is fine, the same contract a section follows.
        assert!(result.is_ok(), "an absent umbrella skips its raw check");
    }

    #[rstest::rstest]
    #[test]
    fn validate_passes_when_a_raw_check_holds() {
        // Given a document whose child section satisfies the raw check.
        let (layer, _storage) = layer("[watchdog.stall]\nenabled = false\n");
        layer.register_raw_check("watchdog", Arc::new(stall_enabled_rejects));

        // When validating.
        let result = layer.validate();

        // Then the configuration as a whole validates.
        assert!(result.is_ok(), "a satisfied raw check is not a refusal");
    }

    #[rstest::rstest]
    #[test]
    fn reload_validated_refuses_a_candidate_a_raw_check_rejects() {
        // Given a layer with a registered raw check whose live snapshot
        // satisfies it.
        let (layer, storage) = layer("[watchdog.stall]\nenabled = false\n");
        layer.register_raw_check("watchdog", Arc::new(stall_enabled_rejects));
        storage
            .write(&doc("[watchdog.stall]\nenabled = true\n"))
            .expect("external write");

        // When reloading through the validated path.
        let result = layer.reload_validated();

        // Then the reload reports failure.
        assert!(
            result.is_err(),
            "a raw-check-violating candidate fails the reload"
        );

        // And the layer still holds the last good snapshot.
        let value = layer.get::<WatchdogCfg>().expect("section still reads");
        assert!(
            !value.stall.enabled,
            "a refused candidate must not blank the running snapshot"
        );
    }

    #[rstest::rstest]
    #[test]
    fn every_handle_reads_the_same_snapshot() {
        // Given a layer and a second handle cloned from it.
        let (layer, _storage) = layer("[watchdog.stall]\ntimeout_secs = 1\n");
        let second = layer.clone();

        // When one handle writes.
        layer
            .put(&WatchdogCfg {
                timeout_secs: 88,
                stall: StallCfg::default(),
            })
            .expect("section writes");

        // Then the other handle sees it without reloading.
        let value = second.get::<WatchdogCfg>().expect("section reads");
        assert_eq!(value.timeout_secs, 88, "handles share one snapshot");
    }
}

#[cfg(test)]
mod read_tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::ConfigLayer;
    use crate::configurable::Configurable;
    use serde::{Deserialize, Serialize};
    use std::sync::Arc;

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    struct Watchdog {
        #[serde(default)]
        timeout_secs: u32,
    }

    impl Configurable for Watchdog {
        const KEY: &'static str = "watchdog.stall";
    }

    fn layer(document: &str) -> ConfigLayer {
        let parsed = document.parse().expect("test TOML parses");
        ConfigLayer::load(Arc::new(crate::InMemoryConfigStorage::new(parsed))).expect("layer loads")
    }

    /// `read` is the defaulting face a render frame or a tool call wants:
    /// a value with no sensible reaction to a bad file.
    #[rstest::rstest]
    #[test]
    fn read_returns_the_section_value() {
        // Given a layer carrying the section.
        let config = layer("[watchdog.stall]\ntimeout_secs = 42\n");

        // When reading it through the defaulting face.
        let read = config.read::<Watchdog>();

        // Then it is the document's value.
        assert_eq!(&*read, &Watchdog { timeout_secs: 42 });
    }

    /// A malformed section is a launch-time error caught by `validate`;
    /// a running frame is better served by the documented default than by
    /// a blank pane.
    #[rstest::rstest]
    #[test]
    fn read_falls_back_to_the_default_for_a_malformed_section() {
        // Given a layer whose section has a wrong-typed field.
        let config = layer("[watchdog.stall]\ntimeout_secs = \"soon\"\n");

        // When reading it through the defaulting face.
        let read = config.read::<Watchdog>();

        // Then the default comes back rather than an error.
        assert_eq!(&*read, &Watchdog::default());
    }
}

/// The section memo: a section parses once per document generation, and
/// every document mutation retires the memo so the next read sees the
/// fresh value. `section_parses` is the observable — it counts parses,
/// so a flat count across many reads is the memo working.
#[cfg(test)]
mod memo_tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use error_stack::Report;
    use serde::{Deserialize, Serialize};
    use std::sync::Arc;

    use super::*;

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    struct Watchdog {
        #[serde(default)]
        timeout_secs: u32,
    }

    impl Configurable for Watchdog {
        const KEY: &'static str = "watchdog.stall";
    }

    /// An in-memory backend whose `write` fails on demand, so a `put` can
    /// be driven through its failed-persist path.
    struct UnwritableStorage {
        inner: InMemoryConfigStorage,
    }

    impl ConfigDocumentStorage for UnwritableStorage {
        fn name(&self) -> &'static str {
            "UnwritableStorage"
        }

        fn read(&self) -> Result<DocumentMut, Report<ConfigError>> {
            self.inner.read()
        }

        fn write(&self, _doc: &DocumentMut) -> Result<(), Report<ConfigError>> {
            Err(Report::new(ConfigError::Storage {
                detail: "write refused by the test".to_owned(),
            }))
        }
    }

    fn layer(document: &str) -> (ConfigLayer, Arc<InMemoryConfigStorage>) {
        let storage = Arc::new(InMemoryConfigStorage::new(
            document.parse().expect("test TOML parses"),
        ));
        let layer = ConfigLayer::load(storage.clone()).expect("layer loads");
        (layer, storage)
    }

    fn unwritable_layer(document: &str) -> ConfigLayer {
        let storage = Arc::new(UnwritableStorage {
            inner: InMemoryConfigStorage::new(document.parse().expect("test TOML parses")),
        });
        ConfigLayer::load(storage).expect("layer loads")
    }

    #[rstest::rstest]
    #[test]
    fn read_parses_a_section_once_per_generation() {
        // Given a layer carrying the section.
        let (config, _storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");

        // When reading the section a hundred times.
        for _ in 0..100 {
            let _ = config.read::<Watchdog>();
        }

        // Then the section was parsed exactly once.
        assert_eq!(config.section_parses(), 1);
    }

    #[rstest::rstest]
    #[test]
    fn read_hands_every_reader_the_same_allocation() {
        // Given a layer carrying the section, read once.
        let (config, _storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        let first = config.read::<Watchdog>();

        // When reading it again.
        let second = config.read::<Watchdog>();

        // Then both handles point at one value.
        assert!(Arc::ptr_eq(&first, &second));
    }

    /// The user edits `jinn.toml` in their editor and the watcher calls
    /// `reload`: the memo must not keep serving the value they changed.
    #[rstest::rstest]
    #[test]
    fn reload_serves_the_externally_edited_value_on_the_next_read() {
        // Given a layer that has already memoized the section's value.
        let (config, storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);

        // When the file changes on disk and the watcher reloads.
        storage.set_document(
            "[watchdog.stall]\ntimeout_secs = 99\n"
                .parse()
                .expect("edited document parses"),
        );
        config.reload().expect("reload succeeds");

        // Then the next read returns the edited value, not the memoized one.
        let read = config.read::<Watchdog>();
        assert_eq!(read.timeout_secs, 99);
    }

    #[rstest::rstest]
    #[test]
    fn reload_reparses_the_section() {
        // Given a layer that has already memoized the section's value.
        let (config, storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        let _ = config.read::<Watchdog>();

        // When the document is reloaded with a changed value.
        storage.set_document(
            "[watchdog.stall]\ntimeout_secs = 99\n"
                .parse()
                .expect("edited document parses"),
        );
        config.reload().expect("reload succeeds");
        let _ = config.read::<Watchdog>();

        // Then the section was parsed a second time for the new generation.
        assert_eq!(config.section_parses(), 2);
    }

    /// The watcher's live path: a validated reload is what production
    /// runs, so the same freshness must hold through it.
    #[rstest::rstest]
    #[test]
    fn reload_validated_serves_the_externally_edited_value_on_the_next_read() {
        // Given a layer that has already memoized the section's value.
        let (config, storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);

        // When the file changes on disk and the watcher reloads, validated.
        storage.set_document(
            "[watchdog.stall]\ntimeout_secs = 99\n"
                .parse()
                .expect("edited document parses"),
        );
        config.reload_validated().expect("reload succeeds");

        // Then the next read returns the edited value, not the memoized one.
        let read = config.read::<Watchdog>();
        assert_eq!(read.timeout_secs, 99);
    }

    #[rstest::rstest]
    #[test]
    fn a_rejected_reload_keeps_serving_the_previous_value() {
        // Given a layer that has already memoized the section's value.
        let (config, storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        config.register::<Watchdog>();
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);

        // When the file is edited into a shape the registered check refuses.
        storage.set_document(
            "[watchdog.stall]\ntimeout_secs = \"soon\"\n"
                .parse()
                .expect("edited document parses"),
        );
        assert!(config.reload_validated().is_err());

        // Then the memo is untouched and still serves the previous value.
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);
    }

    /// An in-app picker saving through `put` is the other way a user
    /// changes a value; the next read must reflect the save.
    #[rstest::rstest]
    #[test]
    fn put_serves_the_saved_value_on_the_next_read() {
        // Given a layer that has already memoized the section's value.
        let (config, _storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);

        // When the user saves a new value through the layer.
        config
            .put(&Watchdog { timeout_secs: 7 })
            .expect("section writes");

        // Then the next read returns the saved value, not the memoized one.
        let read = config.read::<Watchdog>();
        assert_eq!(read.timeout_secs, 7);
    }

    #[rstest::rstest]
    #[test]
    fn a_failed_put_keeps_serving_the_memoized_value() {
        // Given a layer over a backend that refuses writes, with the
        // section already memoized.
        let config = unwritable_layer("[watchdog.stall]\ntimeout_secs = 42\n");
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);

        // When a save fails on disk before memory is touched.
        let result = config.put(&Watchdog { timeout_secs: 7 });

        // Then the memo still serves the value that matches the document.
        assert!(result.is_err());
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);
    }

    #[rstest::rstest]
    #[test]
    fn put_section_value_serves_the_written_leaf_on_the_next_read() {
        // Given a layer that has already memoized the section's value.
        let (config, _storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);

        // When a leaf inside the section is written on its own.
        config
            .put_section_value::<Watchdog>("timeout_secs", Some(&toml::Value::Integer(5)))
            .expect("leaf writes");

        // Then the next read returns the written leaf, not the memoized one.
        let read = config.read::<Watchdog>();
        assert_eq!(read.timeout_secs, 5);
    }

    #[rstest::rstest]
    #[test]
    fn use_storage_serves_the_new_backend_s_value_on_the_next_read() {
        // Given a layer that has already memoized the section's value.
        let (config, _storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        assert_eq!(config.read::<Watchdog>().timeout_secs, 42);

        // When the layer is pointed at a backend carrying another document.
        let other = Arc::new(InMemoryConfigStorage::new(
            "[watchdog.stall]\ntimeout_secs = 3\n"
                .parse()
                .expect("test TOML parses"),
        ));
        config.use_storage(other).expect("storage swaps");

        // Then the next read returns the new backend's value.
        let read = config.read::<Watchdog>();
        assert_eq!(read.timeout_secs, 3);
    }

    #[rstest::rstest]
    #[test]
    fn a_malformed_section_is_not_memoized() {
        // Given a layer whose section has a wrong-typed field.
        let (config, storage) = layer("[watchdog.stall]\ntimeout_secs = \"soon\"\n");

        // When the malformed section is read, then the file is fixed.
        assert!(config.get::<Watchdog>().is_err());
        storage.set_document(
            "[watchdog.stall]\ntimeout_secs = 8\n"
                .parse()
                .expect("fixed document parses"),
        );
        config.reload().expect("reload succeeds");

        // Then the read reflects the fix rather than a memoized default.
        assert_eq!(config.read::<Watchdog>().timeout_secs, 8);
    }

    #[rstest::rstest]
    #[test]
    fn an_arc_held_across_a_reload_keeps_its_value() {
        // Given a handle to the memoized value.
        let (config, storage) = layer("[watchdog.stall]\ntimeout_secs = 42\n");
        let held = config.read::<Watchdog>();

        // When the document is reloaded with a changed value.
        storage.set_document(
            "[watchdog.stall]\ntimeout_secs = 99\n"
                .parse()
                .expect("edited document parses"),
        );
        config.reload().expect("reload succeeds");

        // Then the held handle still shows what it was read at.
        assert_eq!(held.timeout_secs, 42);
    }
}

/// The leaf segment of a [`ConfigList`]'s dotted key, as a `&'static str`.
///
/// The patcher's array-key registry takes `&'static str` path segments.
/// `T::KEY` is an associated const, so its segments are already `'static`.
fn static_leaf<T: ConfigList>() -> &'static str {
    T::KEY.rsplit('.').next().unwrap_or(T::KEY)
}

/// Reads an entry's [`ConfigList::ENTRY_KEY`] value as a comparable string.
///
/// Entries in a legacy file may omit the key field entirely — the same
/// keyless shape the save path prunes — and two entries that both lack a
/// name are distinct keys (each the empty string) only by courtesy; the
/// dedupe treats them as one, which matches how a picker renders them.
fn lookup_entry_key<T: ConfigList>(entry: &T, entry_key: &'static str) -> String {
    toml::Value::try_from(entry)
        .ok()
        .and_then(|value| value.get(entry_key)?.as_str().map(str::to_owned))
        .unwrap_or_default()
}
