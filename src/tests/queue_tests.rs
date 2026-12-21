use crate::Error;
use crate::queue::Queue;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

#[test]
fn runs_of_a_compiling_program_keep_no_worker_from_other_work() {
    let queue = Queue::new(2);
    let (finish_compile, compile_may_finish) = mpsc::channel();
    let compiled = Arc::new(AtomicBool::new(false));

    let sets_compiled = compiled.clone();
    queue
        .compile(1, move || {
            compile_may_finish.recv().unwrap();
            sets_compiled.store(true, Ordering::SeqCst);
        })
        .unwrap();
    let waiting = [vec![1], vec![2, 1], vec![1]].map(|programs| {
        let compiled = compiled.clone();
        queue
            .run(programs, move || Ok(compiled.load(Ordering::SeqCst)))
            .unwrap()
    });

    // With the first compile holding one worker, both of these need the other.
    let (compiles_another, another_compiled) = mpsc::channel();
    queue.compile(3, move || compiles_another.send(()).unwrap()).unwrap();
    another_compiled.recv().unwrap();
    assert!(queue.run(vec![3], || Ok(true)).unwrap().wait().unwrap());

    finish_compile.send(()).unwrap();
    for run in waiting {
        assert!(run.wait().unwrap(), "a run started before its program was compiled");
    }
    queue.shut_down();
}

#[test]
fn a_compile_that_panics_does_not_hold_up_its_runs() {
    let queue = Queue::new(1);
    queue.compile(1, || unreachable!("a compile that panics")).unwrap();
    assert!(queue.run(vec![1], || Ok(true)).unwrap().wait().unwrap());
    queue.shut_down();
}

#[test]
fn a_run_that_panics_fails() {
    let queue = Queue::new(1);
    let run = queue
        .run(Vec::new(), || -> crate::Result<()> {
            unreachable!("a run that panics")
        })
        .unwrap();
    assert!(matches!(run.wait(), Err(Error::RunFailed { .. })));
    assert!(queue.run(Vec::new(), || Ok(true)).unwrap().wait().unwrap());
    queue.shut_down();
}

#[test]
fn shutting_down_drops_runs_still_waiting_for_a_compile() {
    let queue = Queue::new(1);
    let (started, has_started) = mpsc::channel();
    let (finish_compile, compile_may_finish) = mpsc::channel();
    queue
        .compile(1, move || {
            started.send(()).unwrap();
            compile_may_finish.recv().unwrap();
        })
        .unwrap();
    let run = queue.run(vec![1], || Ok(())).unwrap();
    has_started.recv().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| queue.shut_down());
        assert!(matches!(run.wait(), Err(Error::Cancelled)));
        finish_compile.send(()).unwrap();
    });
}
