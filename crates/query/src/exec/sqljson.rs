//! SQL/JSON constructors and `IS JSON`: the `JsonConstructorExpr` and
//! `JsonIsPredicate` parts of executor/execExprInterp.c
//! (`ExecEvalJsonConstructor`, `ExecEvalJsonIsPredicate`).

use super::ExecCx;
use super::expr::ExprState;
use super::jsonfuncs::Hooks;
use crate::nodes::JsonCtorType;
use errors::Result;
use parser::ast::JsonValueType;
use storage::Oid;
use types::Datum;
use types::json as tj;
use types::json::lex::Tok;
use types::jsonb;

const MAX_STACK_KB: i32 = 2048;

/// A compiled `JsonConstructorExpr`.
pub struct JsonCtor {
    pub ctype: JsonCtorType,
    pub jsonb: bool,
    pub absent_on_null: bool,
    pub unique: bool,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
    pub func: Option<ExprState>,
    pub coercion: Option<ExprState>,
}

/// A compiled `JsonIsPredicate`.
pub struct JsonIs {
    pub arg: ExprState,
    pub item_type: JsonValueType,
    pub unique_keys: bool,
    pub base_type: Oid,
}

fn text(s: String) -> Datum {
    Datum::from_bytes(s.into_bytes())
}

impl JsonCtor {
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let res = match &self.func {
            Some(f) => f.eval(row, cx, case)?,
            None => self.build(row, cx, case)?,
        };
        match &self.coercion {
            Some(c) => c.eval(row, cx, Some(&res)),
            None => Ok(res),
        }
    }

    fn build(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let vals = self
            .args
            .iter()
            .map(|a| a.eval(row, cx, case))
            .collect::<Result<Vec<_>>>()?;
        let h = Hooks(&cx.io);
        let any: Vec<tj::AnyArg> = self
            .argtypes
            .iter()
            .copied()
            .zip(vals.iter().cloned())
            .collect();
        let jb = |v: &jsonb::Jv| jsonb::to_datum(v).map(Some);
        Ok(match self.ctype {
            JsonCtorType::Array if self.jsonb => {
                jb(&tj::jsonb_build_array(&any, self.absent_on_null, &h)?)?
            }
            JsonCtorType::Array => Some(text(tj::json_build_array(&any, self.absent_on_null, &h)?)),
            JsonCtorType::Object if self.jsonb => jb(&tj::jsonb_build_object(
                &any,
                self.absent_on_null,
                self.unique,
                &h,
            )?)?,
            JsonCtorType::Object => Some(text(tj::json_build_object(
                &any,
                self.absent_on_null,
                self.unique,
                &h,
            )?)),
            JsonCtorType::Scalar => match &vals[0] {
                None => None,
                Some(d) if self.jsonb => jb(&tj::to_jsonb(d, self.argtypes[0], &h)?)?,
                Some(d) => Some(text(tj::to_json(d, self.argtypes[0], &h)?)),
            },
            JsonCtorType::Parse => match &vals[0] {
                None => None,
                Some(d) => {
                    let s = String::from_utf8_lossy(d.as_bytes());
                    if self.jsonb {
                        jb(&jsonb::parse(&s, true, MAX_STACK_KB)?)?
                    } else {
                        tj::json_validate(&s, true, true)?;
                        Some(d.clone())
                    }
                }
            },
            // Serialize, and a plain JSON(): the first argument is the value.
            _ => vals.into_iter().next().flatten(),
        })
    }
}

impl JsonIs {
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        // A NULL document gives NULL (the step leaves resnull set).
        let Some(js) = self.arg.eval(row, cx, case)? else {
            return Ok(None);
        };
        let res = if self.base_type == types::typoid::JSONB {
            let v = jsonb::from_datum(&js)?;
            match self.item_type {
                JsonValueType::Any => true,
                JsonValueType::Object => matches!(v, jsonb::Jv::Object(_)),
                JsonValueType::Array => matches!(v, jsonb::Jv::Array(_)),
                JsonValueType::Scalar => v.is_scalar(),
            }
        } else {
            let s = String::from_utf8_lossy(js.as_bytes());
            let mut res = match self.item_type {
                JsonValueType::Any => true,
                t => match tj::json_get_first_token(&s, false)? {
                    Tok::ObjectStart => t == JsonValueType::Object,
                    Tok::ArrayStart => t == JsonValueType::Array,
                    Tok::String | Tok::Number | Tok::True | Tok::False | Tok::Null => {
                        t == JsonValueType::Scalar
                    }
                    _ => false,
                },
            };
            if res && (self.unique_keys || self.base_type == types::typoid::TEXT) {
                res = tj::json_validate(&s, self.unique_keys, false)?;
            }
            res
        };
        Ok(Some(Datum::from_bool(res)))
    }
}
