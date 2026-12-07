//! contrib/fuzzystrmatch/daitch_mokotoff.c: Daitch-Mokotoff soundex. The
//! coding chart is in `daitch_mokotoff_tables.rs`.

use crate::daitch_mokotoff_tables::LETTER_;
use types::array::{Array, Elem};
use types::{Datum, Result, typoid};

/// One or two sequential code digits for: start of name, before a vowel,
/// any other.
pub type Codes = [&'static str; 3];

pub struct Letter {
    pub letter: u8,
    pub letters: Option<&'static [Letter]>,
    pub codes: Option<&'static [Codes]>,
}

const DM_CODE_DIGITS: usize = 6;

static END_CODES: &[Codes] = &[["X", "X", "X"]];

/// Mapping from ISO8859-1 to upper-case ASCII, covering the range 0x60..0xFF.
const ISO8859_1_TO_ASCII_UPPER: &[u8] = b"`ABCDEFGHIJKLMNOPQRSTUVWXYZ{|}~                                  !                             ?AAAAAAECEEEEIIIIDNOOOOO*OUUUUYDSAAAAAAECEEEEIIIIDNOOOOO/OUUUUYDY";

/// A node in the soundex code tree (`dm_node`); links are arena indexes.
#[derive(Clone)]
struct Node {
    soundex_length: usize,
    soundex: [u8; DM_CODE_DIGITS],
    is_leaf: bool,
    last_update: i32,
    prev_code_digits: [u8; 2],
    next_code_digits: [u8; 2],
    prev_code_index: i32,
    next_code_index: i32,
    children: [Option<usize>; 10],
    next: [Option<usize>; 2],
}

impl Node {
    fn start() -> Node {
        Node {
            soundex_length: 0,
            soundex: *b"000000",
            is_leaf: false,
            last_update: 0,
            prev_code_digits: [0; 2],
            next_code_digits: [0; 2],
            prev_code_index: 0,
            next_code_index: 0,
            children: [None; 10],
            next: [None; 2],
        }
    }
}

struct Tree {
    nodes: Vec<Node>,
    first: [Option<usize>; 2],
    last: [Option<usize>; 2],
    out: Vec<[u8; DM_CODE_DIGITS]>,
}

impl Tree {
    fn initialize_node(&mut self, n: usize, last_update: i32) {
        let node = &mut self.nodes[n];
        if node.last_update < last_update {
            node.prev_code_digits = node.next_code_digits;
            node.next_code_digits = [0; 2];
            node.prev_code_index = node.next_code_index;
            node.next_code_index = 0;
            node.is_leaf = false;
            node.last_update = last_update;
        }
    }

    fn add_next_code_digit(&mut self, n: usize, code_index: i32, code_digit: u8) {
        let node = &mut self.nodes[n];
        node.next_code_index |= code_index;
        if node.next_code_digits[0] == 0 {
            node.next_code_digits[0] = code_digit;
        } else if node.next_code_digits[0] != code_digit {
            node.next_code_digits[1] = code_digit;
        }
    }

    fn set_leaf(&mut self, n: usize, ix: usize) {
        if !self.nodes[n].is_leaf {
            self.nodes[n].is_leaf = true;
            match self.first[ix] {
                None => self.first[ix] = Some(n),
                Some(_) => {
                    let l = self.last[ix].unwrap();
                    self.nodes[l].next[ix] = Some(n);
                }
            }
            self.last[ix] = Some(n);
            self.nodes[n].next[ix] = None;
        }
    }

    fn find_or_create_child_node(&mut self, parent: usize, code_digit: u8) -> Option<usize> {
        let i = (code_digit - b'0') as usize;
        if let Some(n) = self.nodes[parent].children[i] {
            return (self.nodes[n].soundex_length < DM_CODE_DIGITS).then_some(n);
        }
        let mut node = Node::start();
        node.soundex = self.nodes[parent].soundex;
        node.soundex_length = self.nodes[parent].soundex_length;
        node.soundex[node.soundex_length] = code_digit;
        node.soundex_length += 1;
        node.next_code_index = node.prev_code_index;
        let done = node.soundex_length >= DM_CODE_DIGITS;
        if done {
            self.out.push(node.soundex);
        }
        self.nodes.push(node);
        let id = self.nodes.len() - 1;
        self.nodes[parent].children[i] = Some(id);
        (!done).then_some(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn update_node(
        &mut self,
        node: usize,
        ix_node: usize,
        letter_no: i32,
        prev_code_index: i32,
        next_code_index: i32,
        next_code_digits: &[u8],
        mut digit_no: usize,
    ) {
        let next_code_digit = next_code_digits[digit_no];
        let mut dirty: Vec<usize> = Vec::with_capacity(2);
        self.initialize_node(node, letter_no);
        let (pci, pcd) = (
            self.nodes[node].prev_code_index,
            self.nodes[node].prev_code_digits,
        );
        if pci != 0 && pci & prev_code_index == 0 {
            return;
        }
        if next_code_digit == b'X'
            || (digit_no == 0 && (pcd[0] == next_code_digit || pcd[1] == next_code_digit))
        {
            dirty.push(node);
        }
        if next_code_digit != b'X'
            && (digit_no > 0 || pcd[0] != next_code_digit || pcd[1] != 0)
            && let Some(child) = self.find_or_create_child_node(node, next_code_digit)
        {
            self.initialize_node(child, letter_no);
            dirty.push(child);
        }
        for d in dirty {
            self.add_next_code_digit(d, next_code_index, next_code_digit);
            // (the C increments digit_no once per dirty node, cumulatively)
            digit_no += 1;
            if digit_no < next_code_digits.len() {
                self.update_node(
                    d,
                    ix_node,
                    letter_no,
                    prev_code_index,
                    next_code_index,
                    next_code_digits,
                    digit_no,
                );
            } else {
                self.set_leaf(d, ix_node);
            }
        }
    }

    fn update_leaves(
        &mut self,
        ix_node: &mut usize,
        letter_no: i32,
        codes: &[Codes],
        next_codes: &[Codes],
    ) {
        let ix_next = (*ix_node + 1) & 1;
        self.first[ix_next] = None;
        self.last[ix_next] = None;
        let mut node = self.first[*ix_node];
        while let Some(n) = node {
            for code in codes.iter().take(2).filter(|c| !c[0].is_empty()) {
                let prev_code_index = (code[0].as_bytes()[0] > b'1') as i32 + 1;
                for next_code in next_codes.iter().take(2).filter(|c| !c[0].is_empty()) {
                    let code_index = if letter_no == 0 {
                        0
                    } else if next_code[0].as_bytes()[0] <= b'1' {
                        1
                    } else {
                        2
                    };
                    self.update_node(
                        n,
                        ix_next,
                        letter_no,
                        prev_code_index,
                        code_index,
                        code[code_index as usize].as_bytes(),
                        0,
                    );
                }
            }
            node = self.nodes[n].next[*ix_node];
        }
        *ix_node = ix_next;
    }
}

/// `read_char`: the next character as upper-case ASCII (0 at the end).
fn read_char(s: &[u8], ix: &mut usize) -> u8 {
    const NA: u8 = 0x1a;
    let b = |i: usize| s.get(i).copied().unwrap_or(0);
    let b0 = b(*ix);
    let (c, len) = match b0 {
        0..=0x7f => (b0 as u32, 1),
        0xc0..=0xdf => ((((b0 & 0x1f) as u32) << 6) | (b(*ix + 1) & 0x3f) as u32, 2),
        0xe0..=0xef => (
            (((b0 & 0x0f) as u32) << 12)
                | (((b(*ix + 1) & 0x3f) as u32) << 6)
                | (b(*ix + 2) & 0x3f) as u32,
            3,
        ),
        0xf0..=0xf7 => (
            (((b0 & 0x07) as u32) << 18)
                | (((b(*ix + 1) & 0x3f) as u32) << 12)
                | (((b(*ix + 2) & 0x3f) as u32) << 6)
                | (b(*ix + 3) & 0x3f) as u32,
            4,
        ),
        _ => (b0 as u32, 1),
    };
    if c != 0 {
        *ix += len;
    }
    match c {
        0x5b..=0x5d => NA,
        0..=0x5f => c as u8,
        0x60..=0xff => ISO8859_1_TO_ASCII_UPPER[(c - 0x60) as usize],
        0x0104 | 0x0105 => b'[',
        0x0118 | 0x0119 => b'\\',
        0x0162 | 0x0163 | 0x021a | 0x021b => b']',
        _ => NA,
    }
}

fn read_valid_char(s: &[u8], ix: &mut usize) -> u8 {
    loop {
        let c = read_char(s, ix);
        if c == 0 || (b'A'..=b']').contains(&c) {
            return c;
        }
    }
}

/// `read_letter`: the sound coding of the next letter sequence.
fn read_letter(s: &[u8], ix: &mut usize) -> Option<&'static [Codes]> {
    let c = read_valid_char(s, ix);
    if c == 0 {
        return None;
    }
    let mut letter = &LETTER_[(c - b'A') as usize];
    let mut codes = letter.codes;
    let mut i = *ix;
    while let Some(letters) = letter.letters {
        let c = read_valid_char(s, &mut i);
        if c == 0 {
            break;
        }
        match letters.iter().find(|l| l.letter == c) {
            Some(l) => {
                letter = l;
                if let Some(cs) = l.codes {
                    codes = Some(cs);
                    *ix = i;
                }
            }
            None => break,
        }
    }
    codes
}

/// `daitch_mokotoff_coding`: `None` if there is no encodable character.
fn coding(word: &[u8]) -> Option<Vec<[u8; DM_CODE_DIGITS]>> {
    let mut i = 0;
    let mut codes = read_letter(word, &mut i)?;
    let mut t = Tree {
        nodes: vec![Node::start()],
        first: [Some(0), None],
        last: [None, None],
        out: Vec::new(),
    };
    let (mut ix_node, mut letter_no) = (0usize, 0);
    while t.first[ix_node].is_some() {
        let next = read_letter(word, &mut i);
        t.update_leaves(&mut ix_node, letter_no, codes, next.unwrap_or(END_CODES));
        match next {
            Some(n) => codes = n,
            None => break,
        }
        letter_no += 1;
    }
    let mut node = t.first[ix_node];
    while let Some(n) = node {
        t.out.push(t.nodes[n].soundex);
        node = t.nodes[n].next[ix_node];
    }
    Some(t.out)
}

pub fn daitch_mokotoff(a: &[Option<Datum>], _: &types::DateTimeConfig) -> Result<Option<Datum>> {
    let Some(arg) = &a[0] else { return Ok(None) };
    // the text up to a NUL, as text_to_cstring
    let b = arg.as_bytes();
    let b = &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())];
    let Some(codes) = coding(b) else {
        return Ok(None);
    };
    let items = codes
        .into_iter()
        .map(|c| Some(Datum::from_bytes(c.to_vec())))
        .collect();
    let elem = Elem {
        typ: typoid::TEXT,
        len: -1,
        byval: false,
        align: b'i',
        delim: b',',
    };
    Ok(Some(Array::from_items(typoid::TEXT, items).encode(&elem)))
}
