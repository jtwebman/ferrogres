//! contrib/basic_archive: an archive module (`archive_library`) copying
//! WAL files into `basic_archive.archive_directory`.

use ext::hooks::{ArchiveModule, GucCheck, GucCheckError, GucContext, GucDef, GucKind, GucUnit};
use ext::util::{errcode_for_file_access, strerror};
use ext::{Library, Registry, Result, error};
use std::io::{Read, Write};
use std::path::Path;

pub const LIBRARY: Library = Library {
    name: "basic_archive",
    register: |r: &mut Registry| {
        r.guc(&ARCHIVE_DIRECTORY);
        r.reserve_guc_prefix("basic_archive");
        r.archive_module(&BASIC_ARCHIVE);
    },
};

const MAXPGPATH: usize = 1024;

// matches contrib/basic_archive/basic_archive.c _PG_init
static ARCHIVE_DIRECTORY: GucDef = GucDef {
    name: "basic_archive.archive_directory",
    short_desc: "Archive file destination directory.",
    long_desc: None,
    context: GucContext::Sighup,
    unit: GucUnit::None,
    flags: 0,
    kind: GucKind::Str {
        boot: Some(""),
        check: Some(check_archive_directory),
    },
};

// matches contrib/basic_archive/basic_archive.c check_archive_directory
fn check_archive_directory(_: &GucCheck, s: &str) -> std::result::Result<(), GucCheckError> {
    if !s.is_empty() && s.len() + 64 + 2 >= MAXPGPATH {
        return Err(GucCheckError::detail("Archive directory too long.", vec![]));
    }
    Ok(())
}

struct BasicArchive;
static BASIC_ARCHIVE: BasicArchive = BasicArchive;

macro_rules! file_err {
    ($fmt:literal, $path:expr, $e:expr) => {
        error!(
            errcode_for_file_access($e),
            $fmt,
            $path.to_string(),
            strerror($e)
        )
    };
}

impl ArchiveModule for BasicArchive {
    // matches contrib/basic_archive/basic_archive.c basic_archive_configured
    fn check_configured(
        &self,
        guc: &dyn Fn(&str) -> Option<String>,
    ) -> core::result::Result<(), String> {
        if guc("basic_archive.archive_directory").is_some_and(|d| !d.is_empty()) {
            Ok(())
        } else {
            // "%s is not set."
            Err("basic_archive.archive_directory is not set.".into())
        }
    }

    // matches contrib/basic_archive/basic_archive.c basic_archive_file
    fn archive_file(
        &self,
        guc: &dyn Fn(&str) -> Option<String>,
        datadir: &Path,
        file: &str,
        path: &str,
    ) -> Result<()> {
        let dir = guc("basic_archive.archive_directory").unwrap_or_default();
        let destination = format!("{dir}/{file}");
        let (src, dest) = (datadir.join(path), datadir.join(&destination));
        match std::fs::metadata(&dest) {
            Ok(_) => {
                if compare_files(&src, path, &dest, &destination)? {
                    sync_path(&dest, &destination, false)?;
                    sync_path(&datadir.join(&dir), &dir, true)?;
                    return Ok(());
                }
                return Err(error!(
                    ext::sqlstate::INTERNAL_ERROR,
                    "archive file \"%s\" already exists",
                    destination.as_str()
                ));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(file_err!("could not stat file \"%s\": %m", destination, &e));
            }
            Err(_) => {}
        }
        // a name unlikely to collide with a leftover or another server's
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let temp = format!("{dir}/archtemp.{file}.{}.{ms}", std::process::id());
        let tmp = datadir.join(&temp);
        // copy_file: fails if temp exists
        let copy = || -> std::io::Result<()> {
            let mut from = std::fs::File::open(&src)?;
            let mut buf = Vec::new();
            from.read_to_end(&mut buf)?;
            let mut to = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            to.write_all(&buf)?;
            to.sync_all()
        };
        copy().map_err(|e| file_err!("could not create file \"%s\": %m", temp, &e))?;
        // durable_rename
        std::fs::rename(&tmp, &dest).map_err(|e| {
            error!(
                errcode_for_file_access(&e),
                "could not rename file \"%s\" to \"%s\": %m",
                temp.as_str(),
                destination.as_str(),
                strerror(&e)
            )
        })?;
        sync_path(&dest, &destination, false)?;
        sync_path(&datadir.join(&dir), &dir, true)
    }
}

fn sync_path(p: &Path, shown: &str, _dir: bool) -> Result<()> {
    std::fs::File::open(p)
        .and_then(|f| f.sync_all())
        .map_err(|e| file_err!("could not fsync file \"%s\": %m", shown, &e))
}

// matches contrib/basic_archive/basic_archive.c compare_files
fn compare_files(a: &Path, an: &str, b: &Path, bn: &str) -> Result<bool> {
    let read = |p: &Path, n: &str| {
        std::fs::read(p).map_err(|e| file_err!("could not open file \"%s\": %m", n, &e))
    };
    Ok(read(a, an)? == read(b, bn)?)
}
