//! Shared test support.
//!
//! A `furmi run` child must not outlive the test that started it, even when an
//! assertion panics before the test reaches its own `kill`. [`ChildGuard`] is
//! that safety net: it is a `std::process::Child` shared with the environment
//! that owns it, and whichever of the two goes last kills and reaps it.

#![allow(dead_code)] // each test crate uses a different subset of this module.

use std::cell::RefCell;
use std::io;
use std::process::{Child, Command, ExitStatus};
use std::rc::Rc;

/// A spawned child, shared with the test environment that owns it.
///
/// It has the `Child` methods tests need (`id`, `kill`, `wait`, `try_wait`) and
/// kills and waits for the process when the last holder drops.
#[derive(Clone)]
pub struct ChildGuard {
    child: Rc<RefCell<Child>>,
}

impl ChildGuard {
    pub fn new(child: Child) -> Self {
        ChildGuard {
            child: Rc::new(RefCell::new(child)),
        }
    }

    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self::new(command.spawn()?))
    }

    pub fn id(&self) -> u32 {
        self.child.borrow().id()
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.child.borrow_mut().kill()
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.borrow_mut().wait()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.borrow_mut().try_wait()
    }

    /// Kills and reaps the child unless it already exited. A process that has
    /// gone since the last check is not an error: cleanup never fails a test.
    pub fn kill_and_wait(&mut self) {
        if self.try_wait().ok().flatten().is_none() {
            let _ = self.kill();
            let _ = self.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}
