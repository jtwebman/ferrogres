//! `types::pglz` and `types::lz4` against the C originals: stock's
//! `pglz_compress`/`pglz_decompress` (libpgcommon.a from the stock build)
//! and liblz4's `LZ4_decompress_safe`/`_partial` (the library stock links).
//! A small C oracle is compiled at test time; the test skips when the stock
//! build, liblz4 or `cc` is missing.
//!
//! Random data (incompressible, text-like, runs) is compressed by the C
//! side, then decompressed by both, intact and mutated (flipped bytes,
//! truncated, wrong sizes, slices): results must match exactly, including
//! which inputs fail.

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <stdbool.h>
#include <lz4.h>
typedef struct { int32_t a, b, c, d, e, f; } PGLZ_Strategy;
extern const PGLZ_Strategy *const PGLZ_strategy_always;
extern const PGLZ_Strategy *const PGLZ_strategy_default;
int32_t pglz_compress(const char *s, int32_t slen, char *d, const PGLZ_Strategy *st);
int32_t pglz_decompress(const char *s, int32_t slen, char *d, int32_t rawsize, bool check);
static uint32_t rd32(void) { uint32_t v; if (fread(&v, 4, 1, stdin) != 1) exit(0); return v; }
static char *rdbuf(uint32_t n) { char *b = calloc(n + 64, 1); if (n && fread(b, n, 1, stdin) != 1) exit(1); return b; }
static void reply(int32_t n, const char *d) { fwrite(&n, 4, 1, stdout); if (n > 0) fwrite(d, n, 1, stdout); fflush(stdout); }
int main(void) {
    for (;;) {
        int op = getchar(), method = getchar();
        if (op == EOF) return 0;
        if (op == 'c') {
            uint32_t n = rd32(); char *s = rdbuf(n);
            int cap = method == 1 ? LZ4_compressBound(n) : (int) n + 4;
            char *d = calloc(cap + 1, 1);
            int32_t r = method == 1 ? LZ4_compress_default(s, d, n, cap)
                      : pglz_compress(s, n, d, method == 2 ? PGLZ_strategy_default : PGLZ_strategy_always);
            reply(r, d); free(s); free(d);
        } else {
            int partial = getchar();
            uint32_t n = rd32(); char *s = rdbuf(n);
            uint32_t target = rd32(), cap = rd32();
            char *d = calloc((target > cap ? target : cap) + 1, 1);
            int32_t r;
            if (method == 0)
                r = pglz_decompress(s, n, d, target, !partial);
            else if (partial)
                r = LZ4_decompress_safe_partial(s, d, n, target, cap);
            else
                r = LZ4_decompress_safe(s, d, n, cap);
            reply(r < 0 ? -1 : r, d); free(s); free(d);
        }
    }
}
"#;

fn stock_lib() -> Option<PathBuf> {
    let here = env!("CARGO_MANIFEST_DIR");
    let out = Command::new("git")
        .args(["-C", here, "rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    let common = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    let lib = Path::new(here)
        .join(common)
        .parent()?
        .join("build/pg-install/lib");
    lib.join("libpgcommon.a").exists().then_some(lib)
}

fn lz4_flags() -> Option<Vec<String>> {
    if let Ok(o) = Command::new("pkg-config")
        .args(["--cflags", "--libs", "liblz4"])
        .output()
        && o.status.success()
    {
        return Some(
            String::from_utf8(o.stdout)
                .ok()?
                .split_whitespace()
                .map(String::from)
                .collect(),
        );
    }
    let brew = Path::new("/opt/homebrew/opt/lz4");
    brew.join("include/lz4.h").exists().then(|| {
        vec![
            format!("-I{}/include", brew.display()),
            format!("-L{}/lib", brew.display()),
            "-llz4".into(),
        ]
    })
}

fn build_oracle() -> Option<PathBuf> {
    let lib = stock_lib()?;
    let flags = lz4_flags()?;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let src = dir.join("compress_oracle.c");
    let exe = dir.join("compress_oracle");
    std::fs::write(&src, ORACLE).unwrap();
    let st = Command::new("cc")
        .arg("-O1")
        .arg("-o")
        .arg(&exe)
        .arg(&src)
        .arg(lib.join("libpgcommon.a"))
        .arg(lib.join("libpgport.a"))
        .args(&flags)
        .status()
        .ok()?;
    st.success().then_some(exe)
}

struct Oracle {
    w: BufWriter<std::process::ChildStdin>,
    r: BufReader<std::process::ChildStdout>,
    _child: std::process::Child,
}

impl Oracle {
    fn reply(&mut self) -> Option<Vec<u8>> {
        self.w.flush().unwrap();
        let mut n = [0u8; 4];
        self.r.read_exact(&mut n).unwrap();
        let n = i32::from_le_bytes(n);
        if n < 0 {
            return None;
        }
        let mut v = vec![0; n as usize];
        self.r.read_exact(&mut v).unwrap();
        Some(v)
    }
    fn compress(&mut self, lz4: bool, data: &[u8]) -> Option<Vec<u8>> {
        self.compress_method(lz4 as u8, data)
    }
    /// 0 pglz always, 1 lz4, 2 pglz default strategy.
    fn compress_method(&mut self, method: u8, data: &[u8]) -> Option<Vec<u8>> {
        self.w.write_all(&[b'c', method]).unwrap();
        self.w
            .write_all(&(data.len() as u32).to_le_bytes())
            .unwrap();
        self.w.write_all(data).unwrap();
        self.reply()
    }
    fn decompress(
        &mut self,
        lz4: bool,
        partial: bool,
        src: &[u8],
        target: usize,
        cap: usize,
    ) -> Option<Vec<u8>> {
        self.w.write_all(&[b'd', lz4 as u8, partial as u8]).unwrap();
        self.w.write_all(&(src.len() as u32).to_le_bytes()).unwrap();
        self.w.write_all(src).unwrap();
        self.w.write_all(&(target as u32).to_le_bytes()).unwrap();
        self.w.write_all(&(cap as u32).to_le_bytes()).unwrap();
        self.reply()
    }
}

/// xorshift64*: deterministic, no dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn data(rng: &mut Rng) -> Vec<u8> {
    let len = match rng.below(4) {
        0 => rng.below(40),
        1 => rng.below(300),
        2 => rng.below(5000),
        _ => rng.below(70000),
    };
    let words: [&[u8]; 6] = [
        b"toast ",
        b"chunk ",
        b"pglz ",
        b"lz4 ",
        b"\x00\x00",
        b"abcabcabd",
    ];
    let mut v = Vec::with_capacity(len);
    let kind = rng.below(4);
    while v.len() < len {
        match kind {
            0 => v.push(rng.next() as u8),
            1 => v.extend_from_slice(words[rng.below(words.len())]),
            2 => {
                let b = rng.next() as u8;
                let n = rng.below(300);
                v.extend(std::iter::repeat_n(b, n));
            }
            _ => {
                if rng.below(3) == 0 {
                    v.push(rng.next() as u8);
                } else {
                    v.extend_from_slice(words[rng.below(words.len())]);
                }
            }
        }
    }
    v.truncate(len);
    v
}

fn ours(lz4: bool, partial: bool, src: &[u8], target: usize, cap: usize) -> Option<Vec<u8>> {
    match (lz4, partial) {
        (false, p) => types::pglz::decompress(src, target, !p),
        (true, false) => types::lz4::decompress_safe(src, cap),
        (true, true) => types::lz4::decompress_safe_partial(src, target, cap),
    }
}

#[test]
fn matches_c_decompressors() {
    let Some(exe) = build_oracle() else {
        eprintln!("skipping: needs the stock build (libpgcommon.a), liblz4 and cc");
        return;
    };
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut o = Oracle {
        w: BufWriter::new(child.stdin.take().unwrap()),
        r: BufReader::new(child.stdout.take().unwrap()),
        _child: child,
    };
    let seed = std::env::var("ORACLE_SEED").map_or(0x5eed, |s| s.parse().unwrap());
    let rounds: usize = std::env::var("ORACLE_ROUNDS").map_or(400, |s| s.parse().unwrap());
    let mut rng = Rng(seed);
    let (mut cases, mut failing) = (0, 0);
    for round in 0..rounds {
        let raw = data(&mut rng);
        // Our compressors produce the library's bytes.
        assert_eq!(
            types::pglz::compress(&raw),
            o.compress_method(2, &raw),
            "round {round}: pglz_compress (default strategy)"
        );
        assert!(
            types::lz4::compress_default(&raw) == o.compress_method(1, &raw),
            "round {round}: LZ4_compress_default differs (input {} bytes)",
            raw.len()
        );
        for lz4 in [false, true] {
            let Some(comp) = o.compress(lz4, &raw) else {
                continue; // pglz: incompressible
            };
            assert_eq!(
                ours(lz4, false, &comp, raw.len(), raw.len()).as_deref(),
                Some(&raw[..]),
                "round {round} lz4={lz4}: intact data"
            );
            for _ in 0..12 {
                let mut src = comp.clone();
                match rng.below(5) {
                    0 => {}
                    1 => src.truncate(rng.below(src.len() + 1)),
                    2 => src.push(rng.next() as u8),
                    _ => {
                        for _ in 0..1 + rng.below(3) {
                            if !src.is_empty() {
                                let i = rng.below(src.len());
                                src[i] ^= 1 << rng.below(8);
                            }
                        }
                    }
                }
                let partial = rng.below(2) == 0;
                let cap = match rng.below(4) {
                    0 => raw.len(),
                    1 => raw.len().saturating_sub(rng.below(20)),
                    2 => raw.len() + rng.below(100),
                    _ => rng.below(raw.len() + 1),
                };
                let target = if partial { rng.below(cap + 10) } else { cap };
                let want = o.decompress(lz4, partial, &src, target, cap);
                let got = ours(lz4, partial, &src, target, cap);
                cases += 1;
                if want != got {
                    // Keep the case for a closer look (lib/lz4.c side by side).
                    std::fs::write(concat!(env!("CARGO_TARGET_TMPDIR"), "/mismatch.bin"), &src)
                        .unwrap();
                    std::fs::write(concat!(env!("CARGO_TARGET_TMPDIR"), "/orig.bin"), &comp)
                        .unwrap();
                }
                failing += want.is_none() as usize;
                assert!(
                    want == got,
                    "round {round} lz4={lz4} partial={partial} target={target} cap={cap} \
                     srclen={}: C {:?} vs ours {:?}",
                    src.len(),
                    want.as_ref().map(Vec::len),
                    got.as_ref().map(Vec::len),
                );
            }
        }
    }
    eprintln!("{cases} mutated cases match ({failing} fail in both)");
}
