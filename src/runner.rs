use crate::cache::{CACHE_FILE, Key, ResultCache};
use crate::check::{accepts, check_hash, checked, tokens_match};
use crate::compiler::{Compiler, canonicalize};
use crate::programs::{Program, Programs};
use crate::queue::Queue;
use crate::result::{Output, improves_on, near_the_limit};
use crate::{Check, Error, Limits, Result, RunHandle, RunResult};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The default number of runs at once is the number of cores, but no more than this, so that
/// contention between parallel runs does not change verdicts.
pub const MAX_DEFAULT_WORKERS: usize = 4;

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

/// Compiles C++ programs into a build folder and runs them.
///
/// Programs are named by their source. The first run of a program queues compiling it, ahead of
/// every queued run, so that programs compile in parallel on the workers and `spawn` returns at once.
/// A compile error is returned by the [`wait`](RunHandle::wait) of each run of the program; use
/// [`compile`](Self::compile) to get it sooner. The program is not compiled again for a minute, or
/// until the compile limits change. Each run gets an empty working folder of its own, removed when it
/// ends. Compiled programs and small results stay in the build folder for later runners, which may
/// be in other processes.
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
    cache: Arc<ResultCache>,
    queue: Queue,
    caching: AtomicBool,
    timing_retries: AtomicUsize,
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
            cache: Arc::new(ResultCache::new(build_folder.join(CACHE_FILE))),
            programs: Arc::new(Programs::new(compiler, build_folder)),
            queue: Queue::new(workers),
            caching: AtomicBool::new(true),
            timing_retries: AtomicUsize::new(0),
        })
    }

    /// Sets how many programs compile or run at once; at least one. Raised, it starts queued work.
    pub fn set_workers(&self, workers: usize) {
        self.queue.set_workers(workers);
    }

    /// Limits each compile as [`Limits`] limit a run, so that a program the compiler chokes on
    /// cannot stall the runner. A compile over a limit gives an [`Error::CompilerError`] naming it;
    /// diagnostics past `output_bytes` are cut. [`DEFAULT_COMPILE_LIMITS`](Self::DEFAULT_COMPILE_LIMITS)
    /// by default.
    pub fn set_compile_limits(&self, limits: Limits) {
        self.programs.set_compile_limits(limits);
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
    /// Runs start in the order they are queued, but those of a program still compiling let others go
    /// first. A cached result is returned without compiling or running the program. A compile error
    /// is returned by [`wait`](RunHandle::wait); `spawn` only fails if no worker thread could be
    /// started.
    pub fn spawn<I: Into<Arc<str>>>(&self, source_code: &str, input: I, limits: Limits) -> Result<RunHandle> {
        let input = input.into();
        let hash = self.programs.hash(source_code);
        let key = Key::new(hash, &input, limits);
        if let Some(cached) = self.cached(&key, &[hash]) {
            return Ok(cached);
        }
        let program = self.program(hash, source_code)?;
        let programs = self.programs.clone();
        self.queue_measured(vec![hash], key, limits, move || programs.run(&program, &input, limits))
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
        let hashes: Vec<_> = std::iter::once(hash).chain(checker_hash).collect();
        if let Some(cached) = self.cached(&key, &hashes) {
            return Ok(cached);
        }
        let program = self.program(hash, source_code)?;
        let checker = checker
            .map(|(checker_hash, checker)| self.program(checker_hash, checker))
            .transpose()?;
        let programs = self.programs.clone();
        self.queue_measured(hashes, key, limits, move || {
            let checker = checker
                .as_ref()
                .map(|checker| programs.executable(checker))
                .transpose()?;
            let output = programs.run(&program, &input, limits)?;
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
        let hash = self.programs.hash(source_code);
        let checker = self.program(hash, source_code)?;
        let programs = self.programs.clone();
        self.queue.run(vec![hash], move || {
            accepts(
                Some(&programs.executable(&checker)?),
                &programs.build_folder,
                &input,
                &answer,
                &output,
            )
        })
    }

    /// The program, with its compile queued if it is new to this runner or to be compiled again.
    fn program(&self, hash: u64, source_code: &str) -> Result<Arc<Program>> {
        let (program, new) = self.programs.program(hash, source_code);
        if new {
            let (programs, compiled) = (self.programs.clone(), program.clone());
            self.queue.compile(hash, move || drop(programs.executable(&compiled)))?;
        }
        Ok(program)
    }

    /// The cached result of `key`, if caching is on and it was given enough retries. Using a cached
    /// result counts as using the programs it came from.
    fn cached<T: Output>(&self, key: &Key, programs: &[u64]) -> Option<RunHandle<RunResult<T>>> {
        if !self.caching.load(Ordering::Relaxed) {
            return None;
        }
        let cached = self.cache.get(key, self.timing_retries.load(Ordering::Relaxed))?;
        for &hash in programs {
            self.programs.mark_used(hash);
        }
        Some(RunHandle::finished(cached))
    }

    /// Queues `run`, a run of `programs`, retrying it near the time limit, and caches what it gives.
    fn queue_measured<T, F>(
        &self,
        programs: Vec<u64>,
        key: Key,
        limits: Limits,
        run: F,
    ) -> Result<RunHandle<RunResult<T>>>
    where
        T: Output + Send + 'static,
        F: FnMut() -> Result<RunResult<T>> + Send + 'static,
    {
        let cache = self.caching.load(Ordering::Relaxed).then(|| self.cache.clone());
        let retries = self.timing_retries.load(Ordering::Relaxed);
        self.queue.run(programs, move || {
            let result = best_of(retries, limits, run)?;
            if let Some(cache) = cache {
                cache.insert(key, &result, retries);
            }
            Ok(result)
        })
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.queue.shut_down();
        self.programs.remove_unused(&self.cache);
    }
}
