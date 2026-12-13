//! contrib/auth_delay: sleep before reporting an authentication failure.

use ext::hooks::{ClientAuthHook, GucContext, GucDef, GucKind, GucUnit};
use ext::{Library, Registry};

pub const LIBRARY: Library = Library {
    name: "auth_delay",
    register: |r: &mut Registry| {
        r.guc(&MILLISECONDS);
        r.reserve_guc_prefix("auth_delay");
        r.client_auth_hook(&AUTH_DELAY);
    },
};

// matches contrib/auth_delay/auth_delay.c _PG_init
static MILLISECONDS: GucDef = GucDef {
    name: "auth_delay.milliseconds",
    short_desc: "Milliseconds to delay before reporting authentication failure",
    long_desc: None,
    context: GucContext::Sighup,
    unit: GucUnit::Ms,
    flags: 0,
    kind: GucKind::Int {
        boot: 0,
        min: 0,
        max: i32::MAX / 1000,
    },
};

struct AuthDelay;
static AUTH_DELAY: AuthDelay = AuthDelay;

impl ClientAuthHook for AuthDelay {
    // matches contrib/auth_delay/auth_delay.c auth_delay_checks
    fn client_authentication(&self, _user: &str, ok: bool, guc: &dyn Fn(&str) -> Option<String>) {
        if !ok {
            let ms = guc("auth_delay.milliseconds")
                .and_then(|v| {
                    v.trim_end_matches(|c: char| c.is_ascii_alphabetic())
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(0);
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}
