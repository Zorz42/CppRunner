use crate::compiler::SCRATCH_PREFIX;
use crate::hash::stable_hash;
use crate::result::improves_on;
use crate::{Limits, RunResult};
use log::warn;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub const CACHE_FILE: &str = "results.cache";
pub const MAX_CACHED_OUTPUT_BYTES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct Key {
    program: u64,
    input: u64,
    check: Option<u64>,
    limits: Limits,
}

impl Key {
    pub fn new(program: u64, input: &str, limits: Limits) -> Self {
        Self {
            program,
            input: stable_hash(&[input.as_bytes()]),
            check: None,
            limits,
        }
    }

    pub fn checked(program: u64, input: &str, check: u64, limits: Limits) -> Self {
        Self {
            check: Some(check),
            ..Self::new(program, input, limits)
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Entry {
    Run(RunResult),
    Checked(RunResult<bool>),
}

impl Entry {
    fn improves_on(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Run(result), Self::Run(other)) => improves_on(result, other),
            (Self::Checked(result), Self::Checked(other)) => improves_on(result, other),
            _ => true,
        }
    }
}

/// What a run gives, as the result cache keeps it.
pub trait Cacheable: Sized {
    /// `None` for a result too large to be worth keeping.
    fn entry(result: &RunResult<Self>) -> Option<Entry>;
    fn from_entry(entry: Entry) -> Option<RunResult<Self>>;
}

impl Cacheable for String {
    fn entry(result: &RunResult) -> Option<Entry> {
        let too_large = matches!(result, RunResult::Ok { output, .. } if output.len() > MAX_CACHED_OUTPUT_BYTES);
        (!too_large).then(|| Entry::Run(result.clone()))
    }

    fn from_entry(entry: Entry) -> Option<RunResult> {
        match entry {
            Entry::Run(result) => Some(result),
            Entry::Checked(_) => None,
        }
    }
}

impl Cacheable for bool {
    fn entry(result: &RunResult<Self>) -> Option<Entry> {
        Some(Entry::Checked(*result))
    }

    fn from_entry(entry: Entry) -> Option<RunResult<Self>> {
        match entry {
            Entry::Checked(result) => Some(result),
            Entry::Run(_) => None,
        }
    }
}

/// Results of earlier runs, appended to a file in the build folder, which only this cache's runner
/// uses. Of two results for the same run, the better is kept.
pub struct ResultCache {
    path: PathBuf,
    state: Mutex<State>,
}

/// The results, and how many lines the file has: more than results once some are superseded,
/// unreadable or dropped.
struct State {
    entries: HashMap<Key, Entry>,
    lines: usize,
}

impl State {
    fn keep_better(&mut self, key: Key, entry: Entry) -> bool {
        if self.entries.get(&key).is_some_and(|old| !entry.improves_on(old)) {
            return false;
        }
        self.entries.insert(key, entry);
        true
    }
}

fn to_line(key: &Key, entry: &Entry) -> Option<String> {
    let mut line = serde_json::to_string(&(key, entry)).ok()?;
    line.push('\n');
    Some(line)
}

impl ResultCache {
    pub fn load(path: PathBuf) -> Self {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut state = State { entries: HashMap::new(), lines: 0 };
        for line in text.lines() {
            state.lines += 1;
            if let Some((key, entry)) = parse_line(line) {
                state.keep_better(key, entry);
            }
        }
        Self { path, state: Mutex::new(state) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get<T: Cacheable>(&self, key: &Key) -> Option<RunResult<T>> {
        T::from_entry(self.state().entries.get(key)?.clone())
    }

    /// Appends while holding the lock, so that lines from different threads never interleave.
    pub fn insert<T: Cacheable>(&self, key: Key, result: &RunResult<T>) {
        let Some(entry) = T::entry(result) else { return };
        let Some(line) = to_line(&key, &entry) else { return };
        let mut state = self.state();
        if !state.keep_better(key, entry) {
            return;
        }
        let written = OpenOptions::new().create(true).append(true).open(&self.path).and_then(|mut file| file.write_all(line.as_bytes()));
        match written {
            Ok(()) => state.lines += 1,
            Err(err) => warn!("Could not write to the result cache {}: {err}", self.path.display()),
        }
    }

    /// Forgets the results of programs `keep` turns down, then rewrites the file if it has lines that
    /// are no longer results. The new file replaces the old in one rename, so a runner that does not
    /// end meanwhile leaves the old one whole.
    pub fn compact<F: FnMut(u64) -> bool>(&self, mut keep: F) {
        let mut state = self.state();
        state.entries.retain(|key, _| keep(key.program));
        if state.lines == state.entries.len() {
            return;
        }
        let text: String = state.entries.iter().filter_map(|(key, entry)| to_line(key, entry)).collect();
        match self.replace_file(&text) {
            Ok(()) => state.lines = state.entries.len(),
            Err(err) => warn!("Could not compact the result cache {}: {err}", self.path.display()),
        }
    }

    fn replace_file(&self, text: &str) -> std::io::Result<()> {
        let folder = self.path.parent().unwrap_or_else(|| Path::new("."));
        let mut file = tempfile::Builder::new().prefix(SCRATCH_PREFIX).tempfile_in(folder)?;
        file.write_all(text.as_bytes())?;
        file.persist(&self.path)?;
        Ok(())
    }
}

/// Lines it cannot read are ignored, as a run cut short may leave half of one.
fn parse_line(line: &str) -> Option<(Key, Entry)> {
    let (key, entry): (Key, Entry) = serde_json::from_str(line).ok()?;
    (key.check.is_some() == matches!(entry, Entry::Checked(_))).then_some((key, entry))
}
