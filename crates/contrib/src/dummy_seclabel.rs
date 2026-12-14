//! src/test/modules/dummy_seclabel (dummy_seclabel.c): a security label
//! provider that accepts a fixed set of labels, for tests only.

use ext::hooks::LabelProvider;
use ext::{Cx, Datum, Function, Library, Oid, Registry, Result, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "dummy_seclabel",
    register: |r: &mut Registry| {
        r.label_provider("dummy", &DUMMY);
        r.add(
            "dummy_seclabel_dummy",
            Function::WithCx(|_, _| -> Result<Option<Datum>> { Ok(None) }),
        );
    },
};

struct Dummy;
static DUMMY: Dummy = Dummy;

impl LabelProvider for Dummy {
    // matches dummy_seclabel.c dummy_object_relabel
    fn relabel(&self, cx: &dyn Cx, _: Oid, _: Oid, _: i32, label: Option<&str>) -> Result<()> {
        match label {
            None | Some("unclassified") | Some("classified") => Ok(()),
            Some(l @ ("secret" | "top secret")) => {
                if cx.superuser() {
                    Ok(())
                } else {
                    Err(error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "only superuser can set '%s' label", l
                    ))
                }
            }
            Some(l) => Err(error!(
                sqlstate::INVALID_NAME,
                "'%s' is not a valid security label", l
            )),
        }
    }
}
