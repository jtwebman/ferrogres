//! jsonpath built-ins for the registries.
use std::collections::HashMap;

use crate::{BuiltinCx, BuiltinFull};

pub(crate) fn full(_m: &mut HashMap<&'static str, BuiltinFull>) {}
pub(crate) fn cx(_m: &mut HashMap<&'static str, BuiltinCx>) {}
