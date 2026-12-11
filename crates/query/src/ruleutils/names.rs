//! Column aliases of a query's range table entries, including JOIN USING:
//! ruleutils.c `set_deparse_for_query` (column half), `has_dangerous_join_using`,
//! `set_using_names`, `identify_join_columns`, `set_relation_column_names`,
//! `set_join_column_names`, `colname_is_unique`, `make_colname_unique`.

use super::*;
use std::collections::HashMap;

/// `colname_is_unique`.
fn is_unique(name: &str, c: &Cols, using_names: &[String]) -> bool {
    !(c.colnames.iter().flatten().any(|n| n == name)
        || c.new_colnames.iter().any(|n| n == name)
        || c.parent_using.iter().any(|n| n == name)
        || using_names.iter().any(|n| n == name))
}

/// `name` with `_i` added, the name cut (by whole characters) to fit
/// NAMEDATALEN bytes.
// ponytail: UTF8 bytes; a non-UTF8 database (P1-350e) cuts a long non-ASCII
// name by its stored bytes. Callers have no encoding (plan/ too).
pub(crate) fn suffixed(name: &str, i: u32) -> String {
    let suffix = format!("_{i}");
    let head = types::mb::clip_stored(name, 63 - suffix.len(), "UTF8").0;
    format!("{head}{suffix}")
}

/// `make_colname_unique`.
fn make_unique(name: String, c: &Cols, using_names: &[String]) -> String {
    if is_unique(&name, c, using_names) {
        return name;
    }
    let mut i = 0;
    loop {
        i += 1;
        let m = suffixed(&name, i);
        if is_unique(&m, c, using_names) {
            return m;
        }
    }
}

/// `expand_colnames_array_to`.
fn expand(c: &mut Cols, n: usize) {
    if n > c.colnames.len() {
        c.colnames.resize(n, None);
    }
}

fn node_rti(n: &JoinNode) -> usize {
    match n {
        JoinNode::Rel(r) => *r,
        JoinNode::Join(j) => j.rtindex,
    }
}

struct Names<'q> {
    q: &'q Query,
    cols: Vec<Cols>,
    using_names: Vec<String>,
    unique_using: bool,
}

impl Names<'_> {
    /// `has_dangerous_join_using`.
    fn dangerous(&self, n: &JoinNode) -> bool {
        let JoinNode::Join(j) = n else { return false };
        if self.q.rtable[j.rtindex - 1].alias.is_none() && !j.info.using.is_empty() {
            let RteKind::Join { aliasvars, .. } = &self.q.rtable[j.rtindex - 1].kind else {
                return false;
            };
            if aliasvars
                .iter()
                .take(j.info.mergedcols)
                .any(|a| !matches!(a, Expr::Var(_)))
            {
                return true;
            }
        }
        self.dangerous(&j.larg) || self.dangerous(&j.rarg)
    }

    /// `identify_join_columns`.
    fn identify(&mut self, j: &JoinTree) {
        let rte = &self.q.rtable[j.rtindex - 1];
        let n = rte.eref.colnames.len();
        let (mut left, mut right) = (vec![0usize; n], vec![0usize; n]);
        let mut jcolno = 0;
        for l in &j.info.leftcols {
            if jcolno < n {
                left[jcolno] = *l;
            }
            jcolno += 1;
        }
        for (rcolno, r) in j.info.rightcols.iter().enumerate() {
            if rcolno < j.info.mergedcols {
                if rcolno < n {
                    right[rcolno] = *r;
                }
            } else {
                if jcolno < n {
                    right[jcolno] = *r;
                }
                jcolno += 1;
            }
        }
        let c = &mut self.cols[j.rtindex - 1];
        c.leftrti = node_rti(&j.larg);
        c.rightrti = node_rti(&j.rarg);
        c.leftattnos = left;
        c.rightattnos = right;
    }

    /// `set_using_names`.
    fn using(&mut self, n: &JoinNode, mut parent_using: Vec<String>) {
        let JoinNode::Join(j) = n else { return };
        let rte = &self.q.rtable[j.rtindex - 1];
        let ji = j.rtindex - 1;
        self.identify(j);
        let (lrti, rrti) = (self.cols[ji].leftrti - 1, self.cols[ji].rightrti - 1);
        let (lattnos, rattnos) = (
            self.cols[ji].leftattnos.clone(),
            self.cols[ji].rightattnos.clone(),
        );
        let push = |this: &mut Self, i: usize, colname: &str| {
            if lattnos[i] > 0 {
                expand(&mut this.cols[lrti], lattnos[i]);
                this.cols[lrti].colnames[lattnos[i] - 1] = Some(colname.to_string());
            }
            if rattnos[i] > 0 {
                expand(&mut this.cols[rrti], rattnos[i]);
                this.cols[rrti].colnames[rattnos[i] - 1] = Some(colname.to_string());
            }
        };
        // An unnamed join can't rename: pass the requirements down.
        if rte.alias.is_none() {
            for i in 0..self.cols[ji].colnames.len() {
                if let Some(c) = self.cols[ji].colnames[i].clone() {
                    push(self, i, &c);
                }
            }
        }
        if !j.info.using.is_empty() {
            expand(&mut self.cols[ji], j.info.using.len());
            for (i, u) in j.info.using.iter().enumerate() {
                let colname = match self.cols[ji].colnames[i].clone() {
                    Some(c) => c,
                    None => {
                        let mut c = u.clone();
                        if let Some(a) = &rte.alias
                            && i < a.colnames.len()
                        {
                            c = a.colnames[i].clone();
                        }
                        let c = make_unique(c, &self.cols[ji], &self.using_names);
                        if self.unique_using {
                            self.using_names.push(c.clone());
                        }
                        self.cols[ji].colnames[i] = Some(c.clone());
                        c
                    }
                };
                self.cols[ji].using_names.push(colname.clone());
                parent_using.push(colname.clone());
                push(self, i, &colname);
            }
        }
        self.cols[lrti].parent_using = parent_using.clone();
        self.cols[rrti].parent_using = parent_using.clone();
        self.using(&j.larg, parent_using.clone());
        self.using(&j.rarg, parent_using);
    }

    /// `set_join_column_names`.
    fn join(&mut self, rti: usize, j: &JoinTree) {
        let rte = &self.q.rtable[rti];
        let (lrti, rrti) = (self.cols[rti].leftrti - 1, self.cols[rti].rightrti - 1);
        let (left, right) = (self.cols[lrti].clone(), self.cols[rrti].clone());
        let nold = rte.eref.colnames.len();
        let mut c = std::mem::take(&mut self.cols[rti]);
        expand(&mut c, nold);
        let mut changed_any = false;
        for i in c.using_names.len()..nold {
            let colname = c.colnames[i].clone();
            let real = if c.leftattnos[i] > 0 {
                left.colnames.get(c.leftattnos[i] - 1).cloned().flatten()
            } else if c.rightattnos[i] > 0 {
                right.colnames.get(c.rightattnos[i] - 1).cloned().flatten()
            } else {
                Some(rte.eref.colnames[i].clone())
            };
            let Some(real) = real else {
                c.colnames[i] = None;
                continue;
            };
            let Some(a) = &rte.alias else {
                c.colnames[i] = Some(real);
                continue;
            };
            let colname = colname.unwrap_or_else(|| {
                let n = a.colnames.get(i).cloned().unwrap_or_else(|| real.clone());
                let n = make_unique(n, &c, &self.using_names);
                c.colnames[i] = Some(n.clone());
                n
            });
            changed_any |= colname != real;
        }
        // The columns in the order the join's inputs print them.
        let mut i = 0;
        let (mut lmerged, mut rmerged) = (vec![], vec![]);
        while i < nold && c.leftattnos[i] != 0 && c.rightattnos[i] != 0 {
            c.new_colnames
                .push(c.colnames[i].clone().unwrap_or_default());
            c.is_new_col.push(false);
            lmerged.push(c.leftattnos[i]);
            rmerged.push(c.rightattnos[i]);
            i += 1;
        }
        for (child, merged, side) in [(&left, &lmerged, 0), (&right, &rmerged, 1)] {
            let mut ic = 0;
            for (jc, child_name) in child.new_colnames.iter().enumerate() {
                let is_new = child.is_new_col[jc];
                if !is_new {
                    while ic < child.colnames.len() && child.colnames[ic].is_none() {
                        ic += 1;
                    }
                    ic += 1;
                    if merged.contains(&ic) {
                        continue;
                    }
                    while i < c.colnames.len() && c.colnames[i].is_none() {
                        i += 1;
                    }
                    let _ = side;
                    c.new_colnames
                        .push(c.colnames.get(i).cloned().flatten().unwrap_or_default());
                    i += 1;
                } else if rte.alias.is_some() {
                    let n = make_unique(child_name.clone(), &c, &self.using_names);
                    changed_any |= n != *child_name;
                    c.new_colnames.push(n);
                } else {
                    c.new_colnames.push(child_name.clone());
                }
                c.is_new_col.push(is_new);
            }
        }
        c.printaliases = rte.alias.is_some() && changed_any;
        let _ = j;
        self.cols[rti] = c;
    }

    /// `set_relation_column_names`.
    fn relation(&mut self, rti: usize, real: Vec<Option<String>>) {
        let rte = &self.q.rtable[rti];
        let mut c = std::mem::take(&mut self.cols[rti]);
        expand(&mut c, real.len());
        let noldcolumns = rte.eref.colnames.len();
        let mut changed_any = false;
        for (i, r) in real.iter().enumerate() {
            let Some(r) = r else { continue };
            let colname = match c.colnames[i].clone() {
                Some(n) => n,
                None => {
                    let n = match &rte.alias {
                        Some(a) if i < a.colnames.len() => a.colnames[i].clone(),
                        _ => r.clone(),
                    };
                    let n = make_unique(n, &c, &self.using_names);
                    c.colnames[i] = Some(n.clone());
                    n
                }
            };
            c.new_colnames.push(colname.clone());
            c.is_new_col.push(i >= noldcolumns);
            changed_any |= colname != *r;
        }
        c.printaliases = match &rte.kind {
            RteKind::Relation { .. } => changed_any,
            RteKind::Function { .. } => true,
            RteKind::TableFunc(_) => false,
            _ if rte.alias.as_ref().is_some_and(|a| !a.colnames.is_empty()) => true,
            _ => changed_any,
        };
        self.cols[rti] = c;
    }
}

impl<'a, 'b> Dp<'a, 'b> {
    /// The column half of `set_deparse_for_query`.
    pub(super) fn column_names(&self, q: &Query) -> Vec<Cols> {
        let cat = self.cat();
        let mut nm = Names {
            q,
            cols: vec![Cols::default(); q.rtable.len()],
            using_names: Vec::new(),
            unique_using: false,
        };
        nm.unique_using = q.jointree.fromlist.iter().any(|n| nm.dangerous(n));
        for n in &q.jointree.fromlist {
            nm.using(n, Vec::new());
        }
        let mut joins: HashMap<usize, &JoinTree> = HashMap::new();
        fn collect<'q>(n: &'q JoinNode, out: &mut HashMap<usize, &'q JoinTree>) {
            if let JoinNode::Join(j) = n {
                out.insert(j.rtindex, j);
                collect(&j.larg, out);
                collect(&j.rarg, out);
            }
        }
        for n in &q.jointree.fromlist {
            collect(n, &mut joins);
        }
        for (i, rte) in q.rtable.iter().enumerate() {
            if let RteKind::Join { .. } = rte.kind {
                match joins.get(&(i + 1)) {
                    Some(j) => nm.join(i, j),
                    None => nm.cols[i] = Cols::default(),
                }
                nm.cols[i].is_join = true;
                continue;
            }
            let real: Vec<Option<String>> = match &rte.kind {
                RteKind::Relation { relid, .. } => cat
                    .columns(*relid)
                    .iter()
                    .map(|a| (!a.attisdropped).then(|| a.attname.clone()))
                    .collect(),
                // expandRTE with dropped columns of a composite result
                RteKind::Function {
                    functions,
                    ordinality,
                } if !functions.is_empty() => {
                    let mut real = Vec::new();
                    let mut at = 0;
                    for f in functions {
                        let typ = f.funcexpr.typ();
                        let relid = cat
                            .typ(typ)
                            .filter(|t| t.typtype == b'c' && t.typrelid != 0)
                            .map(|t| t.typrelid);
                        match relid {
                            Some(r) if f.coldefs.is_empty() => real.extend(
                                cat.columns(r)
                                    .iter()
                                    .map(|a| (!a.attisdropped).then(|| a.attname.clone())),
                            ),
                            _ => real.extend((at..at + f.colcount).map(|k| {
                                rte.eref.colnames.get(k).filter(|c| !c.is_empty()).cloned()
                            })),
                        }
                        at += f.colcount;
                    }
                    if *ordinality {
                        real.push(rte.eref.colnames.get(at).cloned());
                    }
                    real
                }
                _ => rte
                    .eref
                    .colnames
                    .iter()
                    .map(|c| (!c.is_empty()).then(|| c.clone()))
                    .collect(),
            };
            nm.relation(i, real);
        }
        nm.cols
    }
}
