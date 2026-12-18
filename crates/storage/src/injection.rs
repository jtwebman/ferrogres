//! Injection points (src/backend/utils/misc/injection_point.c) with the
//! callbacks of src/test/modules/injection_points (`injection_error`,
//! `injection_notice`, `injection_wait`) built in: the module's SQL
//! functions (contrib's `injection_points`) attach them through the
//! extension API. Code paths run a point with `injection_point!`, which
//! compiles to nothing without the `injection-points` feature (and attaching
//! then fails, as in a stock build without `--enable-injection-points`).
//!
//! The server also attaches `FERROGRES_TEST_INJECT=name=action,name=action`
//! at start (crash tests; actions `error`, `notice`, `wait`, `kill`).
//! `kill` aborts the process, the equivalent of SIGKILL for an out-of-process test.

use crate::{Cluster, Transaction};
use errors::{Arg, PgError, Result, sqlstate};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Evaluates to `Result<()>` (always `Ok` when the feature is off):
/// `injection_point!(c, "x")?;` with `c` a [`Cluster`] or a [`Transaction`]
/// (which knows its backend: local points, waits it reports as blocked).
#[cfg(feature = "injection-points")]
#[macro_export]
macro_rules! injection_point {
    ($c:expr, $name:expr) => {
        $c.injection_run($name)
    };
}
#[cfg(not(feature = "injection-points"))]
#[macro_export]
macro_rules! injection_point {
    // (the closure keeps the arguments used; it never runs)
    ($c:expr, $name:expr) => {{
        let _ = || (&$c, $name);
        errors::Result::<()>::Ok(())
    }};
}

const NAME_MAXLEN: usize = 64;
const LIB_MAXLEN: usize = 128;
const FUNC_MAXLEN: usize = 128;
const PRIVATE_MAXLEN: usize = 1024;
const MAX_POINTS: usize = 128;
/// `INJ_MAX_WAIT`: waits at once.
const MAX_WAIT: usize = 8;

struct Point {
    name: String,
    library: String,
    function: String,
    data: Vec<u8>,
    /// `INJ_CONDITION_PID`: runs only in this backend, detached when it
    /// exits (0: everywhere).
    pid: i32,
}

#[derive(Default)]
struct State {
    points: Vec<Point>,
    /// The module's wait slots: point name ("" free), wakeup counter,
    /// waiting backend.
    waits: [(String, u32, i32); MAX_WAIT],
}

#[derive(Default)]
pub struct Points {
    state: Mutex<State>,
    cv: Condvar,
}

impl std::fmt::Debug for Points {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Points")
    }
}

fn internal(m: &'static str, args: Vec<Arg>) -> PgError {
    PgError::new(errors::Severity::Error, sqlstate::INTERNAL_ERROR, m, args)
}

impl Points {
    // matches src/backend/utils/misc/injection_point.c InjectionPointAttach
    pub fn attach(
        &self,
        name: &str,
        library: &str,
        function: &str,
        data: &[u8],
        pid: i32,
    ) -> Result<()> {
        if !cfg!(feature = "injection-points") {
            return Err(internal(
                "injection points are not supported by this build",
                vec![],
            ));
        }
        let long = |what: &'static str, s: &str, max: usize| {
            internal(what, vec![s.into(), ((max - 1) as u32).into()])
        };
        if name.len() >= NAME_MAXLEN {
            return Err(long(
                "injection point name %s too long (maximum of %u characters)",
                name,
                NAME_MAXLEN,
            ));
        }
        if library.len() >= LIB_MAXLEN {
            return Err(long(
                "injection point library %s too long (maximum of %u characters)",
                library,
                LIB_MAXLEN,
            ));
        }
        if function.len() >= FUNC_MAXLEN {
            return Err(long(
                "injection point function %s too long (maximum of %u characters)",
                function,
                FUNC_MAXLEN,
            ));
        }
        if data.len() > PRIVATE_MAXLEN {
            return Err(internal(
                "injection point data too long (maximum of %u bytes)",
                vec![(PRIVATE_MAXLEN as u32).into()],
            ));
        }
        let mut s = self.state.lock().unwrap();
        if s.points.iter().any(|p| p.name == name) {
            return Err(internal(
                "injection point \"%s\" already defined",
                vec![name.into()],
            ));
        }
        if s.points.len() == MAX_POINTS {
            return Err(internal("too many injection points", vec![]));
        }
        s.points.push(Point {
            name: name.into(),
            library: library.into(),
            function: function.into(),
            data: data.to_vec(),
            pid,
        });
        Ok(())
    }

    /// `InjectionPointDetach`: whether it was attached.
    pub fn detach(&self, name: &str) -> bool {
        let mut s = self.state.lock().unwrap();
        let n = s.points.len();
        s.points.retain(|p| p.name != name);
        s.points.len() < n
    }

    /// `IS_INJECTION_POINT_ATTACHED` (whatever its condition).
    pub fn attached(&self, name: &str) -> bool {
        (self.state.lock().unwrap().points.iter()).any(|p| p.name == name)
    }

    /// `InjectionPointList`: name, library, function.
    pub fn list(&self) -> Vec<[String; 3]> {
        let s = self.state.lock().unwrap();
        (s.points.iter())
            .map(|p| [p.name.clone(), p.library.clone(), p.function.clone()])
            .collect()
    }

    /// The module's `injection_points_cleanup`: backend `pid` exits.
    pub fn session_exit(&self, pid: i32) {
        self.state.lock().unwrap().points.retain(|p| p.pid != pid);
    }

    /// Backend `pid` waits in a point (wait event type `InjectionPoint`).
    pub fn waiting(&self, pid: i32) -> Option<String> {
        let s = self.state.lock().unwrap();
        (s.waits.iter())
            .find(|w| w.2 == pid && !w.0.is_empty())
            .map(|w| w.0.clone())
    }

    // matches src/test/modules/injection_points/injection_points.c injection_points_wakeup
    pub fn wakeup(&self, name: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        let Some(w) = s.waits.iter_mut().find(|w| w.0 == name) else {
            return Err(internal(
                "could not find injection point %s to wake up",
                vec![name.into()],
            ));
        };
        w.1 = w.1.wrapping_add(1);
        self.cv.notify_all();
        Ok(())
    }

    /// The function and private data of attached point `name` that runs in
    /// backend `pid`, for callbacks that change the caller's argument.
    pub fn callback(&self, name: &str, pid: i32) -> Option<(String, Vec<u8>)> {
        let s = self.state.lock().unwrap();
        (s.points.iter())
            .find(|p| p.name == name && (p.pid == 0 || p.pid == pid))
            .map(|p| (p.function.clone(), p.data.clone()))
    }

    /// `INJECTION_POINT(name, arg)` in backend `pid` (0: none):
    /// `notice` sends a NOTICE, `interrupts` is `CHECK_FOR_INTERRUPTS`
    /// while waiting.
    pub fn run(
        &self,
        name: &str,
        arg: Option<&str>,
        pid: i32,
        notice: &dyn Fn(PgError),
        interrupts: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let (library, function) = {
            let s = self.state.lock().unwrap();
            match s.points.iter().find(|p| p.name == name) {
                None => return Ok(()),
                Some(p) if p.pid != 0 && p.pid != pid => return Ok(()),
                Some(p) => (p.library.clone(), p.function.clone()),
            }
        };
        // injection_point_cache_load: the callback is the module's
        if library != "injection_points" {
            return Err(internal(
                "could not find library \"%s\" for injection point \"%s\"",
                vec![library.into(), name.into()],
            ));
        }
        let with_arg = |m: &'static str, m_arg: &'static str| match arg {
            Some(a) => (m_arg, vec![name.into(), a.into()]),
            None => (m, vec![name.into()]),
        };
        match function.as_str() {
            "injection_error" => {
                let (m, a) = with_arg(
                    "error triggered for injection point %s",
                    "error triggered for injection point %s (%s)",
                );
                Err(internal(m, a))
            }
            "injection_notice" => {
                let (m, a) = with_arg(
                    "notice triggered for injection point %s",
                    "notice triggered for injection point %s (%s)",
                );
                notice(PgError::new(
                    errors::Severity::Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    m,
                    a,
                ));
                Ok(())
            }
            "injection_wait" => self.wait(name, pid, interrupts),
            "kill" => std::process::abort(),
            _ => Err(internal(
                "could not find function \"%s\" in library \"%s\" for injection point \"%s\"",
                vec![function.into(), library.into(), name.into()],
            )),
        }
    }

    // matches src/test/modules/injection_points/injection_points.c injection_wait
    fn wait(&self, name: &str, pid: i32, interrupts: &dyn Fn() -> Result<()>) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        let Some(i) = s.waits.iter().position(|w| w.0.is_empty()) else {
            return Err(internal(
                "could not find free slot for wait of injection point %s ",
                vec![name.into()],
            ));
        };
        let old = s.waits[i].1;
        s.waits[i].0 = name.into();
        s.waits[i].2 = pid;
        let r = loop {
            if s.waits[i].1 != old {
                break Ok(());
            }
            drop(s);
            if let Err(e) = interrupts() {
                s = self.state.lock().unwrap();
                break Err(e);
            }
            s = self.state.lock().unwrap();
            // (a cancel doesn't notify the condition variable: poll it)
            s = self
                .cv
                .wait_timeout(s, Duration::from_millis(50))
                .unwrap()
                .0;
        };
        s.waits[i].0.clear();
        s.waits[i].2 = 0;
        r
    }
}

impl Cluster {
    pub fn injection_points(&self) -> &Points {
        &self.injection
    }

    /// `FERROGRES_TEST_INJECT`'s `name=action`.
    pub fn injection_attach(&self, name: &str, action: &str) {
        let f = match action {
            "kill" => "kill".to_string(),
            a => format!("injection_{a}"),
        };
        let _ = (self.injection).attach(name, "injection_points", &f, &[], 0);
    }

    /// A point outside any backend's transaction: notices go to the log.
    pub fn injection_run(&self, name: &str) -> Result<()> {
        let notice = |e: PgError| eprintln!("NOTICE:  {}", e.message.render());
        self.injection.run(name, None, 0, &notice, &|| Ok(()))
    }

    /// [`Cluster::injection_run`] in auxiliary process `pid` (its waits
    /// show in `pg_stat_activity`).
    pub fn injection_run_as(&self, name: &str, pid: i32) -> Result<()> {
        let notice = |e: PgError| eprintln!("NOTICE:  {}", e.message.render());
        self.injection.run(name, None, pid, &notice, &|| Ok(()))
    }
}

impl Transaction {
    /// A point in this transaction's backend: notices are queued for the
    /// session, a wait ends on a cancel.
    pub fn injection_run(&self, name: &str) -> Result<()> {
        let c = self.cluster();
        let pid = c.locks.pid_of(self.lock_owner);
        let notice = |e: PgError| self.notice(e);
        c.injection
            .run(name, None, pid, &notice, &|| self.check_cancel())
    }

    /// `IS_INJECTION_POINT_ATTACHED` (always false without the feature).
    pub fn injection_attached(&self, name: &str) -> bool {
        cfg!(feature = "injection-points") && self.cluster().injection.attached(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn attach_run_wait() {
        let p = Arc::new(Points::default());
        let r = p.attach("e", "injection_points", "injection_error", &[], 0);
        if !cfg!(feature = "injection-points") {
            assert!(r.is_err());
            return;
        }
        let none = |_: PgError| panic!("no notice");
        let ok = || Ok(());
        assert!(p.run("e", None, 1, &none, &ok).is_err());
        assert!(p.attach("e", "x", "y", &[], 0).is_err(), "already defined");
        // a local point runs only in its backend and goes with it
        p.attach("l", "injection_points", "injection_error", &[], 7)
            .unwrap();
        assert!(p.run("l", None, 1, &none, &ok).is_ok());
        assert!(p.run("l", None, 7, &none, &ok).is_err());
        p.session_exit(7);
        assert!(!p.attached("l") && p.detach("e") && !p.detach("e"));
        // a wait shows until woken; a wakeup with no waiter fails
        assert!(p.wakeup("w").is_err());
        p.attach("w", "injection_points", "injection_wait", &[], 0)
            .unwrap();
        let q = p.clone();
        let t = std::thread::spawn(move || q.run("w", None, 3, &|_| {}, &|| Ok(())));
        while p.waiting(3).is_none() {
            std::thread::yield_now();
        }
        p.wakeup("w").unwrap();
        t.join().unwrap().unwrap();
        assert!(p.waiting(3).is_none());
    }
}
