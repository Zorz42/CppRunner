use crate::hash::stable_hash;
use crate::result::{Output, improves_on, near_the_limit};
use crate::{Limits, RunResult};
use log::warn;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, hash_map};
use std::fs::OpenOptions;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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

    fn near_the_limit(&self, time_ms: u64) -> bool {
        match self {
            Self::Run(result) => near_the_limit(result, time_ms),
            Self::Checked(result) => near_the_limit(result, time_ms),
        }
    }
}

/// A result, and how many timing retries it was given.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Measured {
    pub entry: Entry,
    pub retries: usize,
}

/// Results of earlier runs, appended to a file in the build folder that several processes may share.
/// Of two results for the same run, the better is kept, with the most retries either was given.
pub struct ResultCache {
    path: PathBuf,
    entries: OnceLock<Mutex<HashMap<Key, Measured>>>,
}

/// Adds a result to the entries, and gives what they now hold for `key` if that changed.
fn keep_better(entries: &mut HashMap<Key, Measured>, key: Key, new: Measured) -> Option<&Measured> {
    match entries.entry(key) {
        hash_map::Entry::Vacant(vacant) => Some(vacant.insert(new)),
        hash_map::Entry::Occupied(occupied) => {
            let kept = occupied.into_mut();
            let (better, retried_more) = (new.entry.improves_on(&kept.entry), new.retries > kept.retries);
            if better {
                kept.entry = new.entry;
            }
            if retried_more {
                kept.retries = new.retries;
            }
            (better || retried_more).then_some(kept)
        }
    }
}

impl ResultCache {
    pub const fn new(path: PathBuf) -> Self {
        Self {
            path,
            entries: OnceLock::new(),
        }
    }

    fn entries(&self) -> &Mutex<HashMap<Key, Measured>> {
        self.entries.get_or_init(|| {
            let bytes = std::fs::read(&self.path).unwrap_or_default();
            let mut entries = HashMap::new();
            for (key, measured) in lines(&bytes).filter_map(parse_line) {
                keep_better(&mut entries, key, measured);
            }
            Mutex::new(entries)
        })
    }

    /// The result of `key`, unless it is near the time limit and was given fewer than `retries`.
    pub fn get<T: Output>(&self, key: &Key, retries: usize) -> Option<RunResult<T>> {
        let entries = self.entries().lock().ok()?;
        let measured = entries.get(key)?;
        if measured.retries < retries && measured.entry.near_the_limit(key.limits.effective_time_ms()) {
            return None;
        }
        T::from_entry(measured.entry.clone())
    }

    /// Writes while holding the lock, so that lines from this process never interleave.
    pub fn insert<T: Output>(&self, key: Key, result: &RunResult<T>, retries: usize) {
        let Some(entry) = T::entry(result) else { return };
        let Ok(mut entries) = self.entries().lock() else { return };
        let Some(measured) = keep_better(&mut entries, key, Measured { entry, retries }) else {
            return;
        };
        let Ok(mut line) = serde_json::to_string(&(key, measured)) else {
            return;
        };
        line.push('\n');
        if let Err(err) = self.append(&line) {
            warn!("Could not write to the result cache {}: {err}", self.path.display());
        }
    }

    /// A run cut short may leave half a line, which `line` must not continue.
    fn append(&self, line: &str) -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        let mut last = *b"\n";
        if let Some(last_byte) = file.metadata()?.len().checked_sub(1) {
            file.seek(SeekFrom::Start(last_byte))?;
            file.read_exact(&mut last)?;
        }
        let separator = if last == *b"\n" { "" } else { "\n" };
        file.write_all(format!("{separator}{line}").as_bytes())
    }

    /// Rewrites the file without the results of programs `keep` turns down and without lines it
    /// cannot read, leaving it untouched if nothing goes. The new file replaces the old in one
    /// rename, so readers never see half of it, but results other processes append meanwhile are
    /// lost, which only costs running them again.
    pub fn retain_programs<F: FnMut(u64) -> bool>(&self, mut keep: F) {
        let mut entries = self.entries.get().and_then(|entries| entries.lock().ok());
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => return warn!("Could not read the result cache {}: {err}", self.path.display()),
        };
        let kept: Vec<_> = lines(&bytes)
            .filter(|line| parse_line(line).is_some_and(|(key, _)| keep(key.program)))
            .flat_map(|line| [line, b"\n"])
            .collect();
        let kept = kept.concat();
        if kept.len() == bytes.len() {
            return;
        }
        if let Err(err) = self.replace_file(&kept) {
            return warn!("Could not trim the result cache {}: {err}", self.path.display());
        }
        if let Some(entries) = &mut entries {
            entries.retain(|key, _| keep(key.program));
        }
    }

    fn replace_file(&self, contents: &[u8]) -> std::io::Result<()> {
        let folder = self.path.parent().unwrap_or_else(|| Path::new("."));
        let mut file = tempfile::Builder::new().prefix(".results-").tempfile_in(folder)?;
        file.write_all(contents)?;
        std::fs::set_permissions(file.path(), self.path.metadata()?.permissions())?;
        file.persist(&self.path)?;
        Ok(())
    }
}

/// The lines as bytes, as a line cut short inside a character is not text, but the others are.
fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|&byte| byte == b'\n')
}

/// Lines it cannot read are ignored, as a run cut short may leave half of one.
fn parse_line(line: &[u8]) -> Option<(Key, Measured)> {
    let (key, measured): (Key, Measured) = serde_json::from_slice(line).ok()?;
    (key.check.is_some() == matches!(measured.entry, Entry::Checked(_))).then_some((key, measured))
}
