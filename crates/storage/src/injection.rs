//! Injection points for crash tests (cf. src/backend/utils/misc/injection_point.c,
//! src/test/modules/injection_points). Compiled only with the
//! `injection-points` feature; without it `injection_point!` expands to nothing.
//!
//! Points are attached per cluster ([`Cluster::injection_attach`]); the server
//! attaches `FERROGRES_TEST_INJECT=name=action,name=action` at start (tests'
//! only way in; actions `error`, `notice`, `wait`, `kill`).
//! `kill` aborts the process, the equivalent of SIGKILL for an out-of-process test.

/// Evaluates to `Result<()>` (always `Ok` when the feature is off): `injection_point!(c, "x")?;`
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
    ($c:expr, $name:expr) => {
        errors::Result::<()>::Ok(())
    };
}

#[cfg(feature = "injection-points")]
mod on {
    use crate::Cluster;
    use errors::{Result, error, sqlstate};
    use std::collections::HashMap;
    use std::sync::{Condvar, Mutex};

    #[derive(Default, Debug)]
    pub struct Points {
        /// point name -> action
        attached: Mutex<HashMap<String, String>>,
        /// names woken and not yet consumed by a waiter
        woken: Mutex<Vec<String>>,
        cv: Condvar,
    }

    impl Cluster {
        pub fn injection_attach(&self, name: &str, action: &str) {
            let mut a = self.injection.attached.lock().unwrap();
            a.insert(name.into(), action.into());
        }

        pub fn injection_detach(&self, name: &str) {
            self.injection.attached.lock().unwrap().remove(name);
            self.injection_wakeup(name);
        }

        /// Release a session blocked in a `wait` point.
        pub fn injection_wakeup(&self, name: &str) {
            self.injection.woken.lock().unwrap().push(name.into());
            self.injection.cv.notify_all();
        }

        pub fn injection_run(&self, name: &str) -> Result<()> {
            let action = self.injection.attached.lock().unwrap().get(name).cloned();
            match action.as_deref() {
                None => Ok(()),
                Some("error") => Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "error triggered for injection point %s", name
                )),
                Some("notice") => {
                    eprintln!("NOTICE:  notice triggered for injection point {name}");
                    Ok(())
                }
                Some("wait") => {
                    let mut w = self.injection.woken.lock().unwrap();
                    loop {
                        if let Some(i) = w.iter().position(|n| n == name) {
                            w.remove(i);
                            return Ok(());
                        }
                        w = self.injection.cv.wait(w).unwrap();
                    }
                }
                Some("kill") => std::process::abort(),
                Some(_) => Ok(()),
            }
        }
    }
}
#[cfg(feature = "injection-points")]
pub use on::Points;
