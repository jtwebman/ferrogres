#!/usr/bin/env python3
"""Translate Snowball-generated C stemmers (upstream
src/backend/snowball/libstemmer/stem_UTF_8_*.c) into Rust modules under
crates/types/src/tsearch/snowball/.

The generated C uses a small, regular subset: int locals, if/else,
while(1), do{}while(0), for, switch on among_var, forward gotos to labels
in an enclosing block, and calls into the Snowball runtime. Gotos become
breaks out of labeled blocks; every loop/switch gets a label so plain
break/continue resolve the way C resolves them.

Usage: tools/snowball_gen.py [lang ...]   (default: all UTF-8 stemmers)
"""
import os
import re
import sys

ROOT = os.path.join(os.path.dirname(__file__), '..', '..', '..')
SRC = os.path.join(ROOT, 'upstream/src/backend/snowball/libstemmer')
OUT = os.path.join(os.path.dirname(__file__), '..', 'src/tsearch/snowball')

# ---------- tokenizer ----------

TOK = re.compile(r"""
    (?P<ws>\s+|/\*.*?\*/|//[^\n]*)
  | (?P<char>'(?:\\.|[^'\\])')
  | (?P<num>0[xX][0-9a-fA-F]+|\d+)
  | (?P<id>[A-Za-z_]\w*)
  | (?P<op>->|\+\+|--|\+=|-=|<<|>>|<=|>=|==|!=|&&|\|\||[-+*/%<>=!~&|^(){}\[\];,:?.])
""", re.S | re.X)


def tokenize(s):
    out = []
    i = 0
    while i < len(s):
        m = TOK.match(s, i)
        if not m:
            raise SyntaxError('bad char %r at %d: %r' % (s[i], i, s[i:i + 40]))
        i = m.end()
        k = m.lastgroup
        if k == 'ws':
            continue
        out.append((k, m.group(k)))
    return out


def char_value(lit):
    body = lit[1:-1]
    if body.startswith('\\'):
        esc = body[1:]
        table = {'n': 10, 't': 9, 'r': 13, '0': 0, '\\': 92, "'": 39, '"': 34}
        if esc in table:
            return table[esc]
        if esc.startswith('x'):
            return int(esc[1:], 16)
        return int(esc, 8)
    return ord(body)

# ---------- parser ----------


class P:
    def __init__(self, toks):
        self.t = toks
        self.i = 0

    def peek(self, k=0):
        return self.t[self.i + k] if self.i + k < len(self.t) else (None, None)

    def next(self):
        tok = self.t[self.i]
        self.i += 1
        return tok

    def expect(self, v):
        tok = self.next()
        if tok[1] != v:
            raise SyntaxError('expected %s got %s at %r' % (v, tok, self.t[self.i - 5:self.i + 5]))

    def accept(self, v):
        if self.peek()[1] == v:
            self.i += 1
            return True
        return False

    # statements
    def block(self):
        self.expect('{')
        stmts = []
        while not self.accept('}'):
            stmts.append(self.stmt())
        return ('block', stmts)

    def stmt(self):
        k, v = self.peek()
        if v == '{':
            return self.block()
        if v == ';':
            self.next()
            return ('empty',)
        if v == 'int':
            self.next()
            decls = []
            while True:
                name = self.next()[1]
                init = None
                if self.accept('='):
                    init = self.expr()
                decls.append(('decl', name, init))
                if self.accept(';'):
                    break
                self.expect(',')
            return decls[0] if len(decls) == 1 else ('block', decls, 'flat')
        if v == 'if':
            self.next()
            self.expect('(')
            c = self.expr()
            self.expect(')')
            th = self.stmt()
            el = None
            if self.accept('else'):
                el = self.stmt()
            return ('if', c, th, el)
        if v == 'while':
            self.next()
            self.expect('(')
            c = self.expr()
            self.expect(')')
            if c != ('num', 1):
                raise SyntaxError('while with condition %r' % (c,))
            return ('while1', self.stmt())
        if v == 'do':
            self.next()
            body = self.stmt()
            self.expect('while')
            self.expect('(')
            c = self.expr()
            self.expect(')')
            self.expect(';')
            if c != ('num', 0):
                raise SyntaxError('do-while with condition %r' % (c,))
            return ('dowhile0', body)
        if v == 'for':
            self.next()
            self.expect('(')
            init = self.expr()
            self.expect(';')
            cond = self.expr()
            self.expect(';')
            step = self.expr()
            self.expect(')')
            return ('for', init, cond, step, self.stmt())
        if v == 'switch':
            self.next()
            self.expect('(')
            e = self.expr()
            self.expect(')')
            self.expect('{')
            cases = []
            while not self.accept('}'):
                if self.accept('case'):
                    val = self.expr()
                    self.expect(':')
                    if cases and not cases[-1][1]:
                        cases[-1][0].append(val)
                    else:
                        cases.append(([val], []))
                elif self.accept('default'):
                    self.expect(':')
                    cases.append(([None], []))
                else:
                    cases[-1][1].append(self.stmt())
            return ('switch', e, cases)
        if v == 'goto':
            self.next()
            lab = self.next()[1]
            self.expect(';')
            return ('goto', lab)
        if v == 'return':
            self.next()
            if self.accept(';'):
                return ('return', None)
            e = self.expr()
            self.expect(';')
            return ('return', e)
        if v == 'break':
            self.next()
            self.expect(';')
            return ('break',)
        if v == 'continue':
            self.next()
            self.expect(';')
            return ('continue',)
        if k == 'id' and self.peek(1)[1] == ':':
            self.next()
            self.next()
            return ('label', v)
        e = self.expr()
        self.expect(';')
        return ('expr', e)

    # expressions
    BIN = [['||'], ['&&'], ['|'], ['^'], ['&'], ['==', '!='], ['<', '>', '<=', '>='],
           ['<<', '>>'], ['+', '-'], ['*', '/', '%']]

    def expr(self):
        lhs = self.binary(0)
        if self.peek()[1] in ('=', '+=', '-='):
            op = self.next()[1]
            rhs = self.expr()
            return ('assign', op, lhs, rhs)
        return lhs

    def binary(self, lvl):
        if lvl == len(self.BIN):
            return self.unary()
        e = self.binary(lvl + 1)
        while self.peek()[1] in self.BIN[lvl]:
            op = self.next()[1]
            r = self.binary(lvl + 1)
            e = ('bin', op, e, r)
        return e

    def unary(self):
        v = self.peek()[1]
        if v in ('!', '-', '~'):
            self.next()
            return ('un', v, self.unary())
        if v == '&':
            self.next()
            return ('addr', self.unary())
        if v == '(' and self.peek(1)[1] in ('void', 'SN_local'):
            self.next()
            ty = self.next()[1]
            if self.accept('*'):
                ty += '*'
            self.expect(')')
            return ('cast', ty, self.unary())
        return self.postfix()

    def postfix(self):
        e = self.primary()
        while True:
            v = self.peek()[1]
            if v == '(':
                self.next()
                args = []
                if not self.accept(')'):
                    while True:
                        args.append(self.expr())
                        if self.accept(')'):
                            break
                        self.expect(',')
                e = ('call', e[1], args)
            elif v == '[':
                self.next()
                i = self.expr()
                self.expect(']')
                e = ('index', e, i)
            elif v == '->':
                self.next()
                e = ('arrow', e, self.next()[1])
            elif v in ('++', '--'):
                self.next()
                e = ('post', v, e)
            else:
                return e

    def primary(self):
        k, v = self.next()
        if k == 'num':
            return ('num', int(v, 0))
        if k == 'char':
            return ('num', char_value(v))
        if k == 'id':
            return ('id', v)
        if v == '(':
            e = self.expr()
            self.expect(')')
            return e
        raise SyntaxError('unexpected %r' % ((k, v),))

# ---------- emitter ----------


class Emit:
    def __init__(self, funcs, symbols):
        self.funcs = funcs
        self.symbols = symbols
        self.n = 0
        self.loops = []  # (kind, label)

    def lab(self):
        self.n += 1
        return "'l%d" % self.n

    # expressions -> (code, type) with type in int/bool
    def ex(self, e):
        t = e[0]
        if t == 'num':
            return (str(e[1]), 'int')
        if t == 'id':
            n = e[1]
            if n in self.symbols:
                return ('&' + n.upper(), 'sym')
            return (n, 'int')
        if t == 'arrow':
            base = e[1]
            if base == ('cast', 'SN_local*', ('id', 'z')):
                return ('z.x.' + e[2], 'int')
            if base == ('id', 'z'):
                if e[2] == 'p':
                    return ('z.p', 'bytes')
                return ('z.' + e[2], 'int')
            raise SyntaxError('arrow %r' % (e,))
        if t == 'index':
            b, bt = self.ex(e[1])
            assert bt == 'bytes', e
            return ('(%s[(%s) as usize] as i32)' % (b, self.int(e[2])), 'int')
        if t == 'un':
            if e[1] == '!':
                return ('!%s' % self.boolp(e[2]), 'bool')
            return ('(%s%s)' % ('!' if e[1] == '~' else '-', self.int(e[2])), 'int')
        if t == 'bin':
            op = e[1]
            if op in ('&&', '||'):
                return ('(%s %s %s)' % (self.bool(e[2]), op, self.bool(e[3])), 'bool')
            if op in ('==', '!=', '<', '>', '<=', '>='):
                return ('(%s %s %s)' % (self.int(e[2]), op, self.int(e[3])), 'bool')
            return ('(%s %s %s)' % (self.int(e[2]), op, self.int(e[3])), 'int')
        if t == 'call':
            return (self.call(e[1], e[2]), 'int')
        if t == 'cast' and e[1] == 'void':
            return ('()', 'unit')
        raise SyntaxError('expr %r' % (e,))

    def int(self, e):
        c, t = self.ex(e)
        if t == 'bool':
            return '(%s as i32)' % c
        assert t == 'int', (e, t)
        return c

    def bool(self, e):
        c, t = self.ex(e)
        if t == 'bool':
            return c
        assert t == 'int', (e, t)
        return '(%s != 0)' % c

    def boolp(self, e):
        c = self.bool(e)
        return c if c.startswith('(') else '(%s)' % c

    def local_sym(self, e):
        assert e[0] == 'arrow' and e[1] == ('cast', 'SN_local*', ('id', 'z')), e
        return e[2]

    def call(self, f, args):
        if f in self.funcs:
            return '%s(z)' % f
        if f in ('find_among', 'find_among_b'):
            fn = args[3]
            fs = 'None' if fn == ('num', 0) else 'Some(%s as Call)' % fn[1]
            return '%s(z, &%s, %s)' % (f, args[1][1].upper(), fs)
        if f in ('in_grouping_U', 'out_grouping_U', 'in_grouping_b_U', 'out_grouping_b_U',
                 'in_grouping', 'out_grouping', 'in_grouping_b', 'out_grouping_b'):
            return '%s(z, &%s, %s, %s, %s)' % (f.lower(), args[1][1].upper(),
                                              self.int(args[2]), self.int(args[3]), self.int(args[4]))
        if f in ('skip_utf8', 'skip_b_utf8'):
            assert self.ex(args[0])[1] == 'bytes'
            return '%s(&z.p, %s, %s, %s)' % (f, self.int(args[1]), self.int(args[2]), self.int(args[3]))
        if f in ('eq_s', 'eq_s_b', 'slice_from_s'):
            sym = '&[]' if args[2] == ('num', 0) else self.ex(args[2])[0]
            return '%s(z, %s, %s)' % (f, self.int(args[1]), sym)
        if f == 'slice_del':
            return 'slice_del(z)'
        if f == 'insert_s':
            return '{ let (a, b) = (%s, %s); insert_s(z, a, b, %s, %s) }' % (
                self.int(args[1]), self.int(args[2]), self.int(args[3]), self.ex(args[4])[0])
        if f == 'insert_v':
            fld = self.local_sym(args[3])
            return '{ let (a, b, t) = (%s, %s, z.x.%s.clone()); insert_s(z, a, b, t.len() as i32, &t) }' % (
                self.int(args[1]), self.int(args[2]), fld)
        if f in ('eq_v', 'eq_v_b'):
            fld = self.local_sym(args[1])
            return '{ let t = z.x.%s.clone(); %s(z, t.len() as i32, &t) }' % (
                fld, 'eq_s' if f == 'eq_v' else 'eq_s_b')
        if f == 'slice_from_v':
            fld = self.local_sym(args[1])
            return '{ let t = z.x.%s.clone(); slice_from_s(z, t.len() as i32, &t) }' % fld
        if f == 'slice_to':
            assert args[1][0] == 'addr'
            fld = self.local_sym(args[1][1])
            return '{ let mut t = std::mem::take(&mut z.x.%s); let r = slice_to(z, &mut t); z.x.%s = t; r }' % (fld, fld)
        if f == 'len_utf8':
            assert self.ex(args[0])[1] == 'bytes'
            return 'len_utf8(&z.p)'
        raise SyntaxError('call %s' % f)

    # statements
    def has_goto(self, s, lab):
        t = s[0]
        if t == 'goto':
            return s[1] == lab
        if t == 'block':
            return any(self.has_goto(x, lab) for x in s[1])
        if t == 'if':
            return self.has_goto(s[2], lab) or (s[3] is not None and self.has_goto(s[3], lab))
        if t in ('while1', 'dowhile0'):
            return self.has_goto(s[1], lab)
        if t == 'for':
            return self.has_goto(s[4], lab)
        if t == 'switch':
            return any(self.has_goto(x, lab) for c in s[2] for x in c[1])
        return False

    def stmts(self, lst, out, ind):
        # flatten 'flat' blocks (multi-declarations)
        flat = []
        for s in lst:
            if s[0] == 'block' and len(s) == 3:
                flat.extend(s[1])
            else:
                flat.append(s)
        lst = flat
        regions = []
        for p, s in enumerate(lst):
            if s[0] == 'label':
                starts = [i for i in range(p) if self.has_goto(lst[i], s[1])]
                if any(self.has_goto(lst[i], s[1]) for i in range(p + 1, len(lst))):
                    raise SyntaxError('backward goto %s' % s[1])
                if not starts:
                    continue
                regions.append((starts[0], p, s[1]))
        for a in regions:
            for b in regions:
                if a[0] < b[0] < a[1] < b[1]:
                    raise SyntaxError('crossing labels %r %r' % (a, b))
        self.range(lst, 0, len(lst), regions, out, ind)

    def range(self, lst, lo, hi, regions, out, ind):
        i = lo
        while i < hi:
            # outermost region starting here (largest end)
            rs = [r for r in regions if r[0] == i and r[1] <= hi]
            if rs:
                r = max(rs, key=lambda r: r[1])
                out.append('%s\'%s: {' % (ind, r[2]))
                inner = [x for x in regions if x is not r and r[0] <= x[0] and x[1] <= r[1]]
                self.range(lst, i, r[1], inner, out, ind + '    ')
                out.append(ind + '}')
                i = r[1]
                continue
            self.stmt(lst[i], out, ind)
            i += 1

    def stmt(self, s, out, ind):
        t = s[0]
        if t == 'block':
            out.append(ind + '{')
            self.stmts(s[1], out, ind + '    ')
            out.append(ind + '}')
        elif t == 'empty' or t == 'label':
            pass
        elif t == 'decl':
            if s[2] is not None:
                out.append('%s%s = %s;' % (ind, s[1], self.int(s[2])))
        elif t == 'expr':
            out.append(ind + self.exprstmt(s[1]) + ';')
        elif t == 'if':
            out.append('%sif %s {' % (ind, self.bool(s[1])))
            self.body(s[2], out, ind + '    ')
            if s[3] is not None:
                out.append(ind + '} else {')
                self.body(s[3], out, ind + '    ')
            out.append(ind + '}')
        elif t in ('while1', 'dowhile0'):
            lab = self.lab()
            self.loops.append((t, lab))
            out.append('%s%s: loop {' % (ind, lab))
            self.body(s[1], out, ind + '    ')
            if t == 'dowhile0':
                out.append('%s    break %s;' % (ind, lab))
            out.append(ind + '}')
            self.loops.pop()
        elif t == 'for':
            lab = self.lab()
            self.loops.append(('for', lab))
            out.append('%s%s;' % (ind, self.exprstmt(s[1])))
            out.append('%s%s: while %s {' % (ind, lab, self.bool(s[2])))
            self.body(s[4], out, ind + '    ')
            out.append('%s    %s;' % (ind, self.exprstmt(s[3])))
            out.append(ind + '}')
            self.loops.pop()
        elif t == 'switch':
            lab = self.lab()
            self.loops.append(('switch', lab))
            out.append('%s%s: {' % (ind, lab))
            out.append('%s    match %s {' % (ind, self.int(s[1])))
            has_default = False
            for vals, body in s[2]:
                last = [x for x in body if x[0] != 'empty']
                if not last or last[-1][0] not in ('break', 'return', 'goto', 'continue'):
                    raise SyntaxError('switch fall-through')
                if vals == [None]:
                    has_default = True
                    pat = '_'
                else:
                    pat = ' | '.join(self.int(v) for v in vals)
                out.append('%s        %s => {' % (ind, pat))
                self.stmts(body, out, ind + '            ')
                out.append(ind + '        }')
            if not has_default:
                out.append(ind + '        _ => {}')
            out.append(ind + '    }')
            out.append(ind + '}')
            self.loops.pop()
        elif t == 'goto':
            out.append("%sbreak '%s;" % (ind, s[1]))
        elif t == 'return':
            out.append('%sreturn %s;' % (ind, self.int(s[1]) if s[1] else ''))
        elif t == 'break':
            out.append('%sbreak %s;' % (ind, self.loops[-1][1]))
        elif t == 'continue':
            for kind, lab in reversed(self.loops):
                if kind == 'switch':
                    continue
                if kind == 'for':
                    raise SyntaxError('continue in for')
                out.append('%s%s %s;' % (ind, 'break' if kind == 'dowhile0' else 'continue', lab))
                break
        else:
            raise SyntaxError('stmt %r' % (s,))

    def body(self, s, out, ind):
        if s[0] == 'block':
            self.stmts(s[1], out, ind)
        else:
            self.stmts([s], out, ind)

    def exprstmt(self, e):
        if e[0] == 'assign':
            lhs = self.ex(e[2])
            assert lhs[1] == 'int', e
            return '%s %s %s' % (lhs[0], e[1], self.int(e[3]))
        if e[0] == 'post':
            lhs = self.ex(e[2])
            return '%s %s 1' % (lhs[0], '+=' if e[1] == '++' else '-=')
        if e[0] == 'cast' and e[1] == 'void':
            return '()'
        c, _ = self.ex(e)
        return 'let _ = ' + c


def collect_decls(s, acc):
    t = s[0]
    if t == 'decl':
        acc.add(s[1])
    elif t == 'block':
        for x in s[1]:
            collect_decls(x, acc)
    elif t == 'if':
        collect_decls(s[2], acc)
        if s[3] is not None:
            collect_decls(s[3], acc)
    elif t in ('while1', 'dowhile0'):
        collect_decls(s[1], acc)
    elif t == 'for':
        collect_decls(s[4], acc)
    elif t == 'switch':
        for c in s[2]:
            for x in c[1]:
                collect_decls(x, acc)


def gen(lang):
    path = os.path.join(SRC, 'stem_UTF_8_%s.c' % lang)
    src = open(path).read()
    src = re.sub(r'^#.*$', '', src, flags=re.M)
    src = re.sub(r'/\*.*?\*/', '', src, flags=re.S)
    out = ['//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_%s.c`' % lang,
           '//! by `crates/types/tools/snowball_gen.py`; do not edit.',
           '#![allow(non_upper_case_globals, non_snake_case, unused_mut, unused_variables,',
           '         unused_assignments, unused_labels, unused_parens, unreachable_code, dead_code, clippy::all)]',
           '', 'use super::*;', '']
    # local struct
    m = re.search(r'struct SN_local \{(.*?)\};', src, re.S)
    fields = re.findall(r'(int|unsigned char|symbol \*)\s*(\w+);', m.group(1)) if m else []
    out.append('#[derive(Default)]')
    out.append('pub struct Local {')
    for ty, name in fields:
        if ty.startswith('symbol'):
            out.append('    pub %s: Vec<u8>,' % name)
        else:
            out.append('    pub %s: i32,' % name)
    out.append('}')
    out.append('')
    out.append('type Z = Env<Local>;')
    out.append('type Call = fn(&mut Z) -> i32;')
    out.append('')
    symbols = set()
    for m in re.finditer(r'static const symbol (\w+)\[\d*\] = \{([^}]*)\};', src):
        name, body = m.group(1), m.group(2)
        vals = [char_value(v) if v.startswith("'") else int(v, 0)
                for v in [x.strip() for x in body.split(',')] if v]
        symbols.add(name)
        out.append('static %s: [u8; %d] = [%s];' % (name.upper(), len(vals), ', '.join(map(str, vals))))
    for m in re.finditer(r'static const unsigned char (\w+)\[\] = \{([^}]*)\};', src):
        name, body = m.group(1), m.group(2)
        vals = [x.strip() for x in body.split(',') if x.strip()]
        out.append('static %s: [u8; %d] = [%s];' % (name.upper(), len(vals), ', '.join(vals)))
    for m in re.finditer(r'static const struct among (\w+)\[(\d+)\] = \{(.*?)\n\};', src, re.S):
        name, n, body = m.group(1), m.group(2), m.group(3)
        rows = re.findall(r'\{\s*(-?\d+),\s*(\w+),\s*(-?\d+),\s*(-?\d+),\s*(-?\d+)\s*\}', body)
        assert len(rows) == int(n), (name, n, len(rows))
        out.append('static %s: [Among; %s] = [' % (name.upper(), n))
        for size, s, sub, res, fn in rows:
            out.append('    Among { s: %s, substring_i: %s, result: %s, function: %s },' % (
                '&[]' if s == '0' else '&' + s.upper(), sub, res, fn))
        out.append('];')
    out.append('')
    # functions
    funcs = {}
    for m in re.finditer(r'(?:static|extern) int (\w+)\(struct SN_env \* z\) \{', src):
        name = m.group(1)
        i = m.end() - 1
        depth = 0
        j = i
        while True:
            if src[j] == '{':
                depth += 1
            elif src[j] == '}':
                depth -= 1
                if depth == 0:
                    break
            j += 1
        funcs[name] = src[i:j + 1]
    em = Emit(set(funcs), symbols)
    for name, body in funcs.items():
        ast = P(tokenize(body)).block()
        decls = set()
        collect_decls(ast, decls)
        # for-loop counters are declared as `int i;`
        pub = 'pub ' if name.endswith('_stem') else ''
        rname = 'stem' if name.endswith('_stem') else name
        out.append('%sfn %s(z: &mut Z) -> i32 {' % (pub, rname))
        for d in sorted(decls):
            out.append('    let mut %s: i32 = 0;' % d)
        em.n = 0
        em.stmts(ast[1], out, '    ')
        out.append('}')
        out.append('')
    return '\n'.join(out) + '\n'


def main():
    langs = sys.argv[1:] or sorted(
        f[len('stem_UTF_8_'):-2] for f in os.listdir(SRC) if f.startswith('stem_UTF_8_'))
    os.makedirs(OUT, exist_ok=True)
    for lang in langs:
        code = gen(lang)
        with open(os.path.join(OUT, lang + '.rs'), 'w') as f:
            f.write(code)
        print(lang, len(code.splitlines()), 'lines')


if __name__ == '__main__':
    main()
