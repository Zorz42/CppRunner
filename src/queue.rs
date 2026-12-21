use crate::lock::lock;
use crate::{Error, Result};
use log::warn;
use std::collections::{HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;

type Job = Box<dyn FnOnce() + Send>;

/// Programs are named by their hash.
struct Compile {
    program: u64,
    job: Job,
}

struct Run {
    programs: Vec<u64>,
    cancelled: Arc<AtomicBool>,
    job: Job,
}

enum Task {
    Compile(Compile),
    Run(Run),
}

#[derive(Default)]
struct Tasks {
    /// Compiles start before runs, so that the programs of queued runs compile in parallel.
    compiles: VecDeque<Compile>,
    runs: VecDeque<Run>,
    /// The programs whose compile is queued or going.
    compiling: HashSet<u64>,
    threads: usize,
    shutdown: bool,
}

impl Tasks {
    fn push(&mut self, task: Task) {
        match task {
            Task::Compile(compile) => {
                self.compiling.insert(compile.program);
                self.compiles.push_back(compile);
            }
            Task::Run(run) => self.runs.push_back(run),
        }
    }

    /// The next task to start. Runs of a program still compiling are passed over: they would only
    /// keep their workers waiting, and so other programs from compiling.
    fn pop(&mut self) -> Option<Task> {
        if let Some(compile) = self.compiles.pop_front() {
            return Some(Task::Compile(compile));
        }
        let is_ready = |run: &Run| !run.programs.iter().any(|program| self.compiling.contains(program));
        let ready = self.runs.iter().position(is_ready)?;
        self.runs.remove(ready).map(Task::Run)
    }
}

struct Shared {
    tasks: Mutex<Tasks>,
    changed: Condvar,
    workers: AtomicUsize,
}

impl Shared {
    fn next_task(&self) -> Option<Task> {
        let mut tasks = lock(&self.tasks);
        loop {
            if tasks.shutdown || tasks.threads > self.workers.load(Ordering::Relaxed) {
                tasks.threads -= 1;
                return None;
            }
            if let Some(task) = tasks.pop() {
                return Some(task);
            }
            tasks = self.changed.wait(tasks).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn work(&self) {
        while let Some(task) = self.next_task() {
            match task {
                Task::Compile(compile) => {
                    (compile.job)();
                    lock(&self.tasks).compiling.remove(&compile.program);
                    self.changed.notify_all();
                }
                Task::Run(run) => {
                    if !run.cancelled.load(Ordering::Relaxed) {
                        (run.job)();
                    }
                }
            }
        }
    }
}

/// Compiles and runs waiting for the worker threads, which start as they are needed.
pub struct Queue {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Queue {
    pub fn new(workers: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                tasks: Mutex::new(Tasks::default()),
                changed: Condvar::new(),
                workers: AtomicUsize::new(workers),
            }),
            threads: Mutex::new(Vec::new()),
        }
    }

    /// Sets how many tasks go at once; at least one. Raised, it starts queued ones.
    pub fn set_workers(&self, workers: usize) {
        let workers = workers.max(1);
        self.shared.workers.store(workers, Ordering::Relaxed);
        let mut tasks = lock(&self.shared.tasks);
        let wanted = workers.min(tasks.threads + tasks.compiles.len() + tasks.runs.len());
        while tasks.threads < wanted {
            if let Err(err) = self.start_thread(&mut tasks) {
                warn!("Could not start another worker thread: {err}");
                break;
            }
        }
        drop(tasks);
        self.shared.changed.notify_all();
    }

    /// Queues compiling `program`, ahead of every run.
    pub fn compile<W: FnOnce() + Send + 'static>(&self, program: u64, work: W) -> Result<()> {
        let job = move || drop(catch_unwind(AssertUnwindSafe(work)));
        self.push(Task::Compile(Compile {
            program,
            job: Box::new(job),
        }))
    }

    /// Queues a run of `programs`, which starts once none of them has a compile in the queue.
    pub fn run<T, W>(&self, programs: Vec<u64>, work: W) -> Result<RunHandle<T>>
    where
        T: Send + 'static,
        W: FnOnce() -> Result<T> + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = move || {
            let result = catch_unwind(AssertUnwindSafe(work));
            let _ = sender.send(result.unwrap_or_else(|_panic| Err(Error::run_failed("the worker thread panicked"))));
        };
        self.push(Task::Run(Run {
            programs,
            cancelled: cancelled.clone(),
            job: Box::new(job),
        }))?;
        Ok(RunHandle { receiver, cancelled })
    }

    fn push(&self, task: Task) -> Result<()> {
        let mut tasks = lock(&self.shared.tasks);
        if tasks.threads < self.shared.workers.load(Ordering::Relaxed) {
            match self.start_thread(&mut tasks) {
                Ok(()) => {}
                Err(err) if tasks.threads == 0 => {
                    return Err(Error::run_failed(format!("could not start a worker thread: {err}")));
                }
                Err(err) => warn!("Could not start another worker thread: {err}"),
            }
        }
        tasks.push(task);
        drop(tasks);
        self.shared.changed.notify_one();
        Ok(())
    }

    fn start_thread(&self, tasks: &mut Tasks) -> std::io::Result<()> {
        let shared = self.shared.clone();
        let thread = std::thread::Builder::new()
            .name("cpprunner-worker".to_owned())
            .spawn(move || shared.work())?;
        tasks.threads += 1;
        lock(&self.threads).push(thread);
        Ok(())
    }

    /// Drops what has not started and waits for the rest to end.
    pub fn shut_down(&self) {
        let unstarted = {
            let mut tasks = lock(&self.shared.tasks);
            tasks.shutdown = true;
            (std::mem::take(&mut tasks.compiles), std::mem::take(&mut tasks.runs))
        };
        drop(unstarted);
        self.shared.changed.notify_all();
        for thread in lock(&self.threads).drain(..) {
            let _ = thread.join();
        }
    }
}

/// A run queued by [`Runner::spawn`](crate::Runner::spawn),
/// [`Runner::spawn_checked`](crate::Runner::spawn_checked) or
/// [`Runner::spawn_check`](crate::Runner::spawn_check).
/// Dropping it skips the run if it has not started yet; a run already going is not stopped.
#[must_use = "a run is only useful if it is waited for"]
pub struct RunHandle<T = crate::RunResult> {
    receiver: mpsc::Receiver<Result<T>>,
    cancelled: Arc<AtomicBool>,
}

impl<T> RunHandle<T> {
    pub(crate) fn finished(result: T) -> Self {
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
