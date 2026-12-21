use crate::cache::{CACHE_FILE, Key, ResultCache};
use crate::check::{accepts, check_hash, checked, tokens_match};
use crate::compiler::{Compiler, SCRATCH_PREFIX, canonicalize, is_program_source};
use crate::exec::run_executable;
use crate::result::{Output, improves_on, near_the_limit};
use crate::{Check, Error, Limits, Result, RunResult};
use log::{debug, warn};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

/// The default number of runs at once is the number of cores, but no more than this, so that
/// contention between parallel runs does not change verdicts.
pub const MAX_DEFAULT_WORKERS: usize = 4;

/// A compiled program or scratch folder not used for this long is removed when a runner is dropped.
pub const UNUSED_FILE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How often a runner marks a program it keeps using as used, so that other runners do not remove it.
pub const MARK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A program's last use is the modification time of its source, as its executable cannot be
/// written to while it runs on Windows.
fn mark_used(source: &Path) {
    let marked = std::fs::File::options()
        .write(true)
        .open(source)
        .and_then(|file| file.set_modified(SystemTime::now()));
    match marked {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            debug!("{} is gone, so it was not marked as used", source.display())
        }
        Err(err) => warn!("Could not mark {} as used: {err}", source.display()),
    }
}

/// Removes a file unless it is already gone.
fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn unused_for(path: &Path) -> Option<Duration> {
    SystemTime::now()
        .duration_since(path.metadata().ok()?.modified().ok()?)
        .ok()
}

fn best_of<O: Output, F: FnMut() -> Result<RunResult<O>>>(
    retries: usize,
    limits: Limits,
    mut run: F,
) -> Result<RunResult<O>> {
    let mut best = run()?;
    if near_the_limit(&best, limits.effective_time_ms()) {
        for _ in 0..retries {
            let again = run()?;
            if improves_on(&again, &best) {
                best = again;
            }
        }
    }
    Ok(best)
}

struct Task {
    cancelled: Arc<AtomicBool>,
    job: Box<dyn FnOnce(&ResultCache) + Send>,
}

#[derive(Default)]
struct Queue {
    /// Compiles start before runs, so that the programs of queued runs compile in parallel.
    compiles: VecDeque<Task>,
    runs: VecDeque<Task>,
    threads: usize,
    shutdown: bool,
}

impl Queue {
    const fn tasks(&mut self, compile: bool) -> &mut VecDeque<Task> {
        if compile { &mut self.compiles } else { &mut self.runs }
    }
}

struct Shared {
    queue: Mutex<Queue>,
    work: Condvar,
    workers: AtomicUsize,
    cache: ResultCache,
}

impl Shared {
    fn next_task(&self) -> Option<Task> {
        let mut queue = lock(&self.queue);
        loop {
            if queue.shutdown || queue.threads > self.workers.load(Ordering::Relaxed) {
                queue.threads -= 1;
                return None;
            }
            if let Some(task) = queue.compiles.pop_front().or_else(|| queue.runs.pop_front()) {
                return Some(task);
            }
            queue = self.work.wait(queue).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn work(&self) {
        while let Some(task) = self.next_task() {
            if !task.cancelled.load(Ordering::Relaxed) {
                (task.job)(&self.cache);
            }
        }
    }
}

/// A program this runner compiled or is compiling. Whatever needs it first compiles it, and whatever
/// needs it meanwhile waits for that.
pub struct Program {
    hash: u64,
    source_code: Box<str>,
    executable: Mutex<Option<Result<Arc<Path>>>>,
}

pub struct Programs {
    compiler: Compiler,
    compile_limits: Mutex<Limits>,
    build_folder: PathBuf,
    known: Mutex<HashMap<u64, Arc<Program>>>,
    marked: Mutex<HashMap<u64, Instant>>,
    mark_interval: Duration,
}

impl Programs {
    pub fn new(compiler: Compiler, build_folder: PathBuf, mark_interval: Duration) -> Self {
        Self {
            compiler,
            compile_limits: Mutex::new(Runner::DEFAULT_COMPILE_LIMITS),
            build_folder,
            known: Mutex::new(HashMap::new()),
            marked: Mutex::new(HashMap::new()),
            mark_interval,
        }
    }

    fn hash(&self, source_code: &str) -> u64 {
        self.compiler.program_hash(source_code)
    }

    /// The program, and whether it is new to this runner.
    pub fn program(&self, hash: u64, source_code: &str) -> (Arc<Program>, bool) {
        let mut known = lock(&self.known);
        if let Some(program) = known.get(&hash) {
            return (program.clone(), false);
        }
        let program = Arc::new(Program {
            hash,
            source_code: source_code.into(),
            executable: Mutex::new(None),
        });
        known.insert(hash, program.clone());
        (program, true)
    }

    /// Compiles the program unless it already is, or again if its executable is gone, as another
    /// runner removes it once it seems unused for a week. A failed compile is forgotten, so that
    /// the next spawn of the program tries again.
    pub fn executable(&self, program: &Program) -> Result<Arc<Path>> {
        let mut executable = lock(&program.executable);
        if executable
            .as_ref()
            .is_none_or(|executable| executable.as_ref().is_ok_and(|path| !path.exists()))
        {
            // Copied out first: a guard among the arguments would be held for the whole compile, and
            // so let only one program compile at a time.
            let limits = *lock(&self.compile_limits);
            let compiled = self
                .compiler
                .compile_cached(&self.build_folder, &program.source_code, limits);
            *executable = Some(compiled.map(Into::into));
        }
        let executable = executable.as_ref().unwrap_or_else(|| unreachable!("just compiled"));
        if executable.is_ok() {
            self.mark_used(program.hash);
        }
        executable.as_ref().map(Arc::clone).map_err(|err| {
            let mut known = lock(&self.known);
            if known
                .get(&program.hash)
                .is_some_and(|known| std::ptr::eq(Arc::as_ptr(known), program))
            {
                known.remove(&program.hash);
            }
            err.duplicate()
        })
    }

    /// Marks a program used, at most once per `mark_interval`.
    fn mark_used(&self, hash: u64) {
        let now = Instant::now();
        let mut marked = lock(&self.marked);
        if marked
            .get(&hash)
            .is_none_or(|last| now.duration_since(*last) >= self.mark_interval)
        {
            marked.insert(hash, now);
            drop(marked);
            mark_used(&Compiler::source_path(&self.build_folder, hash));
        }
    }
}

/// A run queued by [`Runner::spawn`], [`Runner::spawn_checked`] or [`Runner::spawn_check`].
/// Dropping it skips the run if it has not started yet; a run already going is not stopped.
#[must_use = "a run is only useful if it is waited for"]
pub struct RunHandle<T = RunResult> {
    receiver: mpsc::Receiver<Result<T>>,
    cancelled: Arc<AtomicBool>,
}

impl<T> RunHandle<T> {
    fn finished(result: T) -> Self {
        let (sender, receiver) = mpsc::channel();
        let _ = sender.send(Ok(result));
        Self {
            receiver,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Waits for the run to end. [`Error::Cancelled`] if the runner was dropped before it started.
    pub fn wait(self) -> Result<T> {
        self.receiver.recv().unwrap_or(Err(Error::Cancelled))
    }
}

impl<T> Drop for RunHandle<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Compiles C++ programs into a build folder and runs them.
///
/// Programs are named by their source. The first run of a program queues compiling it, ahead of
/// every queued run, so that programs compile in parallel on the workers and `spawn` returns at once.
/// A compile error is returned by the [`wait`](RunHandle::wait) of each run of the program; use
/// [`compile`](Self::compile) to get it sooner. Compiled programs and small results stay in the build
/// folder for later runners, which may be in other processes.
/// Dropping a runner, once its runs have ended, removes the programs no runner used for a week.
/// Every method takes `&self`, so a runner can be shared between threads.
///
/// ```
/// use cpprunner::{Limits, RunResult, Runner};
///
/// let build_folder = tempfile::tempdir()?;
/// let runner = Runner::new(build_folder.path())?;
/// let double = "#include <iostream>\nint main() { int n; std::cin >> n; std::cout << 2 * n; }";
///
/// let handles = ["1", "2", "3"].map(|input| runner.spawn(double, input, Limits::default()));
/// let mut outputs = Vec::new();
/// for handle in handles {
///     match handle?.wait()? {
///         RunResult::Ok { output, .. } => outputs.push(output),
///         other => panic!("{other:?}"),
///     }
/// }
/// assert_eq!(outputs, ["2", "4", "6"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Runner {
    programs: Arc<Programs>,
    caching: AtomicBool,
    timing_retries: AtomicUsize,
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Runner {
    /// The default [`set_compile_limits`](Self::set_compile_limits): ten seconds, 2 GiB of memory
    /// and 1 MiB of diagnostics.
    pub const DEFAULT_COMPILE_LIMITS: Limits = Limits {
        time_ms: 10_000,
        memory_kb: Some(2 << 20),
        output_bytes: 1 << 20,
    };

    /// Uses `build_folder`, created if missing, and the compiler `GCC_PATH` names.
    pub fn new(build_folder: &Path) -> Result<Self> {
        let compiler = Compiler::detect()?;
        std::fs::create_dir_all(build_folder).map_err(Error::io(build_folder))?;
        let build_folder = canonicalize(build_folder)?;
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(MAX_DEFAULT_WORKERS);
        Ok(Self {
            caching: AtomicBool::new(true),
            timing_retries: AtomicUsize::new(0),
            shared: Arc::new(Shared {
                queue: Mutex::new(Queue::default()),
                work: Condvar::new(),
                workers: AtomicUsize::new(workers),
                cache: ResultCache::new(build_folder.join(CACHE_FILE)),
            }),
            threads: Mutex::new(Vec::new()),
            programs: Arc::new(Programs::new(compiler, build_folder, MARK_INTERVAL)),
        })
    }

    /// Sets how many programs compile or run at once; at least one. Raised, it starts queued work.
    pub fn set_workers(&self, workers: usize) {
        let workers = workers.max(1);
        self.shared.workers.store(workers, Ordering::Relaxed);
        let mut queue = lock(&self.shared.queue);
        let wanted = workers.min(queue.threads + queue.compiles.len() + queue.runs.len());
        while queue.threads < wanted {
            if let Err(err) = self.start_thread(&mut queue) {
                warn!("Could not start another worker thread: {err}");
                break;
            }
        }
        drop(queue);
        self.shared.work.notify_all();
    }

    /// Limits each compile as [`Limits`] limit a run, so that a program the compiler chokes on
    /// cannot stall the runner. A compile over a limit gives an [`Error::CompilerError`] naming it;
    /// diagnostics past `output_bytes` are cut. [`DEFAULT_COMPILE_LIMITS`](Self::DEFAULT_COMPILE_LIMITS)
    /// by default.
    pub fn set_compile_limits(&self, limits: Limits) {
        *lock(&self.programs.compile_limits) = limits;
    }

    /// Whether results are looked up in and added to the result cache, which holds every checked run,
    /// time out, memory limit and crash, and successful runs whose output is at most 64 bytes. Of
    /// two results of the same run, it keeps the better: a pass over a failure, then the faster. On
    /// by default.
    pub fn set_result_cache(&self, enabled: bool) {
        self.caching.store(enabled, Ordering::Relaxed);
    }

    /// How many more times a run is measured when it timed out or used over half its time limit, as
    /// timing varies between runs. The best measurement counts and is cached. A result cached after
    /// fewer retries than this is measured again if it is that near the limit. None by default.
    pub fn set_timing_retries(&self, retries: usize) {
        self.timing_retries.store(retries, Ordering::Relaxed);
    }

    /// Compiles `source_code` now, in this thread, unless this runner already did. Runs compile their
    /// program when needed, so this is only for getting compile errors before running, or for
    /// compiling ahead of time.
    pub fn compile(&self, source_code: &str) -> Result<()> {
        let (program, _new) = self.programs.program(self.programs.hash(source_code), source_code);
        self.programs.executable(&program).map(drop)
    }

    /// Queues a run of `source_code` on `input`, and compiling it first if this runner has not yet.
    /// Runs start in the order they are queued. A cached result is returned without compiling or
    /// running the program. A compile error is returned by [`wait`](RunHandle::wait); `spawn` only
    /// fails if no worker thread could be started.
    pub fn spawn<I: Into<Arc<str>>>(&self, source_code: &str, input: I, limits: Limits) -> Result<RunHandle> {
        let input = input.into();
        let hash = self.programs.hash(source_code);
        let key = Key::new(hash, &input, limits);
        if let Some(cached) = self.cached(&key, &[hash]) {
            return Ok(cached);
        }
        let program = self.program(hash, source_code)?;
        let programs = self.programs.clone();
        self.queue_measured(key, limits, move || {
            run_executable(&programs.executable(&program)?, &[], &input, limits)
        })
    }

    /// As [`spawn`](Self::spawn), but the output is checked against `answer`, and only whether it
    /// was accepted is kept. That is small, so checked runs are always cached. A checker program is
    /// compiled before the run starts.
    pub fn spawn_checked<I: Into<Arc<str>>, A: Into<Arc<str>>>(
        &self,
        source_code: &str,
        input: I,
        answer: A,
        check: &Check,
        limits: Limits,
    ) -> Result<RunHandle<RunResult<bool>>> {
        let (input, answer) = (input.into(), answer.into());
        let hash = self.programs.hash(source_code);
        let checker = check.source().map(|checker| (self.programs.hash(checker), checker));
        let checker_hash = checker.map(|(checker_hash, _)| checker_hash);
        let key = Key::checked(hash, &input, check_hash(checker_hash.unwrap_or(0), &answer), limits);
        if let Some(cached) = self.cached(
            &key,
            &[Some(hash), checker_hash].into_iter().flatten().collect::<Vec<_>>(),
        ) {
            return Ok(cached);
        }
        let program = self.program(hash, source_code)?;
        let checker = checker
            .map(|(checker_hash, checker)| self.program(checker_hash, checker))
            .transpose()?;
        let programs = self.programs.clone();
        self.queue_measured(key, limits, move || {
            let checker = checker
                .as_ref()
                .map(|checker| programs.executable(checker))
                .transpose()?;
            let output = run_executable(&programs.executable(&program)?, &[], &input, limits)?;
            checked(output, |output| {
                accepts(checker.as_deref(), &programs.build_folder, &input, &answer, output)
            })
        })
    }

    /// Queues checking `output` against `answer`: whether `check` accepts it. Only a checker program
    /// is really queued, compiled first if this runner has not yet.
    pub fn spawn_check<I: Into<Arc<str>>, A: Into<Arc<str>>, O: Into<Arc<str>>>(
        &self,
        check: &Check,
        input: I,
        answer: A,
        output: O,
    ) -> Result<RunHandle<bool>> {
        let (input, answer, output) = (input.into(), answer.into(), output.into());
        let Some(source_code) = check.source() else {
            return Ok(RunHandle::finished(tokens_match(&output, &answer)));
        };
        let checker = self.program(self.programs.hash(source_code), source_code)?;
        let programs = self.programs.clone();
        self.queue(move |_cache| {
            accepts(
                Some(&programs.executable(&checker)?),
                &programs.build_folder,
                &input,
                &answer,
                &output,
            )
        })
    }

    /// The program, with its compile queued if it is new to this runner.
    fn program(&self, hash: u64, source_code: &str) -> Result<Arc<Program>> {
        let (program, new) = self.programs.program(hash, source_code);
        if new {
            let (programs, compiled) = (self.programs.clone(), program.clone());
            let compile = move |_cache: &ResultCache| {
                let _ = catch_unwind(AssertUnwindSafe(|| programs.executable(&compiled)));
            };
            self.push(
                true,
                Task {
                    cancelled: Arc::new(AtomicBool::new(false)),
                    job: Box::new(compile),
                },
            )?;
        }
        Ok(program)
    }

    /// The cached result of `key`, if caching is on and it was given enough retries. Using a cached
    /// result counts as using the programs it came from.
    fn cached<T: Output>(&self, key: &Key, programs: &[u64]) -> Option<RunHandle<RunResult<T>>> {
        if !self.caching.load(Ordering::Relaxed) {
            return None;
        }
        let cached = self
            .shared
            .cache
            .get(key, self.timing_retries.load(Ordering::Relaxed))?;
        for &hash in programs {
            self.programs.mark_used(hash);
        }
        Some(RunHandle::finished(cached))
    }

    /// Queues `run`, retrying it near the time limit, and caches what it gives.
    fn queue_measured<T: Output + Send + 'static, F: FnMut() -> Result<RunResult<T>> + Send + 'static>(
        &self,
        key: Key,
        limits: Limits,
        run: F,
    ) -> Result<RunHandle<RunResult<T>>> {
        let caching = self.caching.load(Ordering::Relaxed);
        let retries = self.timing_retries.load(Ordering::Relaxed);
        self.queue(move |cache| {
            let result = best_of(retries, limits, run)?;
            if caching {
                cache.insert(key, &result, retries);
            }
            Ok(result)
        })
    }

    fn queue<T: Send + 'static, W: FnOnce(&ResultCache) -> Result<T> + Send + 'static>(
        &self,
        work: W,
    ) -> Result<RunHandle<T>> {
        let (sender, receiver) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = move |cache: &ResultCache| {
            let result = catch_unwind(AssertUnwindSafe(|| work(cache)))
                .unwrap_or_else(|_panic| Err(Error::run_failed("the worker thread panicked")));
            let _ = sender.send(result);
        };
        self.push(
            false,
            Task {
                cancelled: cancelled.clone(),
                job: Box::new(job),
            },
        )?;
        Ok(RunHandle { receiver, cancelled })
    }

    fn push(&self, compile: bool, task: Task) -> Result<()> {
        let mut queue = lock(&self.shared.queue);
        queue.tasks(compile).push_back(task);
        if queue.threads < self.shared.workers.load(Ordering::Relaxed) {
            match self.start_thread(&mut queue) {
                Ok(()) => {}
                Err(err) if queue.threads == 0 => {
                    queue.tasks(compile).pop_back();
                    return Err(Error::run_failed(format!("could not start a worker thread: {err}")));
                }
                Err(err) => warn!("Could not start another worker thread: {err}"),
            }
        }
        drop(queue);
        self.shared.work.notify_one();
        Ok(())
    }

    fn start_thread(&self, queue: &mut Queue) -> std::io::Result<()> {
        let shared = self.shared.clone();
        let thread = std::thread::Builder::new()
            .name("cpprunner-worker".to_owned())
            .spawn(move || shared.work())?;
        queue.threads += 1;
        lock(&self.threads).push(thread);
        Ok(())
    }

    /// A program's executable goes before its source, so that one still running elsewhere keeps its
    /// source and is tried again next time. A scratch folder that old belongs to no live compile.
    /// Once a program goes, the result cache drops every program whose source is gone.
    fn remove_unused_files(&self) {
        let build_folder = &self.programs.build_folder;
        let Ok(entries) = std::fs::read_dir(build_folder) else {
            return;
        };
        let mut removed_a_program = false;
        for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
            if unused_for(&path).is_none_or(|unused| unused < UNUSED_FILE_LIFETIME) {
                continue;
            }
            let removed = if is_program_source(&path) {
                remove_file(&Compiler::executable_path(&path)).and_then(|()| std::fs::remove_file(&path))
            } else if path.is_dir()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(SCRATCH_PREFIX))
            {
                std::fs::remove_dir_all(&path)
            } else {
                continue;
            };
            match removed {
                Ok(()) => {
                    debug!("Removed {}, unused for over a week", path.display());
                    removed_a_program |= is_program_source(&path);
                }
                Err(err) => warn!("Could not remove {} from the build folder: {err}", path.display()),
            }
        }
        if removed_a_program {
            let mut present = HashMap::new();
            self.shared.cache.retain_programs(|hash| {
                *present
                    .entry(hash)
                    .or_insert_with(|| Compiler::source_path(build_folder, hash).exists())
            });
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let unstarted = {
            let mut queue = lock(&self.shared.queue);
            queue.shutdown = true;
            (std::mem::take(&mut queue.compiles), std::mem::take(&mut queue.runs))
        };
        drop(unstarted);
        self.shared.work.notify_all();
        for thread in lock(&self.threads).drain(..) {
            let _ = thread.join();
        }
        self.remove_unused_files();
    }
}
