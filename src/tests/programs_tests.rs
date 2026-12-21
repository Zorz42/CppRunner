use crate::compiler::canonicalize;
use crate::programs::Programs;
use crate::tests::common::fake_compiler;
use crate::{Error, Limits, Runner};
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;

const REJECTS: &str = "echo compiled >> \"$(dirname \"$0\")/log\"; echo rejected >&2; exit 1";
/// Leaves no source to install, which is an I/O error and not the program's fault.
const LOSES_THE_SOURCE: &str = "echo compiled >> \"$(dirname \"$0\")/log\"; rm \"$(dirname \"$output\")\"/*.cpp";

struct Setup {
    tools: TempDir,
    _build_folder: TempDir,
    programs: Programs,
}

impl Setup {
    fn new(compiler: &str) -> Self {
        let (tools, build_folder) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let compiler = fake_compiler(tools.path(), compiler);
        let programs = Programs::new(compiler, canonicalize(build_folder.path()).unwrap());
        Self {
            tools,
            _build_folder: build_folder,
            programs,
        }
    }

    /// Needs the program once more, as a spawn does.
    fn fail_to_compile(&self) -> Error {
        let (program, _new) = self.programs.program(1, "");
        self.programs.executable(&program).unwrap_err()
    }

    fn compiles(&self) -> usize {
        let log: &Path = &self.tools.path().join("log");
        std::fs::read_to_string(log).unwrap().lines().count()
    }
}

/// The compiler gives up unless another compile starts while it waits.
#[test]
fn programs_compile_in_parallel() {
    let waits_for_another = "folder=$(dirname \"$0\")\n: > \"$folder/started-$$\"
        for _ in $(seq 100); do
            if [ \"$(ls \"$folder\" | grep -c started-)\" -ge 2 ]; then : > \"$output\"; exit; fi
            sleep 0.1
        done
        echo no other compile started >&2; exit 1";
    let setup = Setup::new(waits_for_another);
    let programs = &setup.programs;
    std::thread::scope(|scope| {
        let compiles = [1, 2]
            .map(|hash| scope.spawn(move || programs.executable(&programs.program(hash, &format!("// {hash}")).0)));
        for compile in compiles {
            compile.join().unwrap().unwrap();
        }
    });
}

#[test]
fn a_program_that_does_not_compile_is_compiled_once() {
    let setup = Setup::new(REJECTS);
    for _ in 0..3 {
        let error = setup.fail_to_compile();
        assert!(
            matches!(&error, Error::CompilerError { stderr, .. } if stderr == "rejected\n"),
            "{error:?}"
        );
    }
    assert_eq!(setup.compiles(), 1);
}

#[test]
fn new_compile_limits_are_tried() {
    let setup = Setup::new(REJECTS);
    setup.fail_to_compile();
    setup.programs.set_compile_limits(Limits::new());
    setup.fail_to_compile();
    setup.fail_to_compile();
    assert_eq!(setup.compiles(), 2);
    setup.programs.set_compile_limits(Runner::DEFAULT_COMPILE_LIMITS);
    setup.fail_to_compile();
    assert_eq!(setup.compiles(), 3);
}

#[test]
fn compile_errors_are_forgotten_after_a_while() {
    let mut setup = Setup::new(REJECTS);
    setup.programs.compile_error_lifetime = Duration::ZERO;
    setup.fail_to_compile();
    setup.fail_to_compile();
    assert_eq!(setup.compiles(), 2);
}

#[test]
fn what_already_waits_for_a_program_gets_its_old_error() {
    let mut setup = Setup::new(REJECTS);
    setup.programs.compile_error_lifetime = Duration::ZERO;
    let (program, _new) = setup.programs.program(1, "");
    for _ in 0..3 {
        setup.programs.executable(&program).unwrap_err();
    }
    assert_eq!(setup.compiles(), 1);
}

#[test]
fn errors_of_the_machine_are_not_remembered() {
    let setup = Setup::new(LOSES_THE_SOURCE);
    for _ in 0..2 {
        let error = setup.fail_to_compile();
        assert!(matches!(error, Error::Io { .. }), "{error:?}");
    }
    assert_eq!(setup.compiles(), 2);
}
