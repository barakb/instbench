//! Allocation counting (`--memory`): how many allocations a benchmark makes
//! and how many bytes it asks for, plus its peak resident memory.
//!
//! instbench preloads a small library into the benchmark (shim/alloc_shim.c,
//! built by build.rs and embedded in this binary) that wraps glibc's malloc
//! family and adds each allocation into a page of shared memory. The page is
//! a memfd instbench creates and maps too; the benchmark gets its descriptor
//! in [`ENV`]. Forked children share the mapping and exec'd children map it
//! again, so the whole process tree adds up, and instbench can read the page
//! while the benchmark runs, which is how a region's allocations are counted.
//!
//! These runs are separate from the instruction runs: the wrappers add
//! instructions of their own to every allocation.
//!
//! The shim sees only allocations that go through glibc's malloc: not a
//! statically linked program (it ignores `LD_PRELOAD`; the run fails rather
//! than report nothing), and not an allocator compiled into the program
//! (jemalloc, mimalloc), whose allocations it can't see at all.

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail};

use crate::config::Command;
use crate::counters::Event;
use crate::measure::{self, Control, Counts, Options};

/// The environment variable that carries the shared page's descriptor.
pub const ENV: &str = "INSTBENCH_ALLOC";

/// The shim, as built for this binary.
static SHIM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libinstbench_alloc.so"));

// The page's layout, as in shim/alloc_shim.c: a header line (magic, next
// stripe, attached processes) and STRIPES lines of (allocs, bytes, frees).
const MAGIC: u64 = 0x3143_4f4c_4c41_424b;
const STRIPES: usize = 64;
const LINE_WORDS: usize = 8;
const PAGE_WORDS: usize = LINE_WORDS * (1 + STRIPES);
const PAGE_BYTES: usize = PAGE_WORDS * 8;
const ATTACHED: usize = 2;

/// Allocation totals at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Allocations {
    pub allocs: u64,
    pub bytes: u64,
    pub frees: u64,
}

impl Allocations {
    fn since(self, earlier: Allocations) -> Allocations {
        Allocations {
            allocs: self.allocs.wrapping_sub(earlier.allocs),
            bytes: self.bytes.wrapping_sub(earlier.bytes),
            frees: self.frees.wrapping_sub(earlier.frees),
        }
    }

    fn add(&mut self, other: Allocations) {
        self.allocs += other.allocs;
        self.bytes += other.bytes;
        self.frees += other.frees;
    }
}

/// The shared page the shim counts into.
pub struct Page {
    fd: OwnedFd,
    words: *const AtomicU64,
}

// SAFETY: the mapping is only accessed through atomics, and lives as long as
// the Page.
unsafe impl Send for Page {}
unsafe impl Sync for Page {}

impl Page {
    pub fn new() -> Result<Page> {
        // SAFETY: memfd_create takes a NUL-terminated name.
        let fd = unsafe { libc::memfd_create(c"instbench-alloc".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("memfd_create");
        }
        // SAFETY: fd is new and owned here.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        File::from(fd.try_clone()?).set_len(PAGE_BYTES as u64)?;
        // SAFETY: a shared mapping of the memfd just sized to PAGE_BYTES.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("mmap of the allocation page");
        }
        let page = Page {
            fd,
            words: p as *const AtomicU64,
        };
        page.word(0).store(MAGIC, Ordering::Release);
        Ok(page)
    }

    fn word(&self, i: usize) -> &AtomicU64 {
        assert!(i < PAGE_WORDS);
        // SAFETY: in bounds of the mapping, which is 8-byte aligned.
        unsafe { &*self.words.add(i) }
    }

    /// The totals so far, over every process that counts into the page.
    pub fn read(&self) -> Allocations {
        let mut total = Allocations::default();
        for s in 1..=STRIPES {
            let line = s * LINE_WORDS;
            total.add(Allocations {
                allocs: self.word(line).load(Ordering::Relaxed),
                bytes: self.word(line + 1).load(Ordering::Relaxed),
                frees: self.word(line + 2).load(Ordering::Relaxed),
            });
        }
        total
    }

    /// How many processes loaded the shim and mapped the page.
    pub fn attached(&self) -> u64 {
        self.word(ATTACHED).load(Ordering::Relaxed)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: unmaps the mapping made in new.
        unsafe { libc::munmap(self.words as *mut libc::c_void, PAGE_BYTES) };
    }
}

/// The shim's path on disk, written once per content into the user's cache
/// directory (`$XDG_CACHE_HOME/instbench` or `~/.cache/instbench`), never a
/// shared directory, where another user could put a file of that name first.
/// Where the cache can't be written (a read-only home, a build sandbox), a
/// private temporary directory for this process holds it.
fn shim_path() -> Result<&'static Path> {
    static PATH: OnceLock<std::result::Result<PathBuf, String>> = OnceLock::new();
    PATH.get_or_init(|| {
        cache_dir()
            .and_then(|dir| write_shim(&dir))
            .or_else(|_| {
                static PRIVATE: OnceLock<tempfile::TempDir> = OnceLock::new();
                let dir = tempfile::Builder::new().prefix("instbench-").tempdir()?;
                write_shim(PRIVATE.get_or_init(|| dir).path())
            })
            .map_err(|e| format!("{e:#}"))
    })
    .as_deref()
    .map_err(|e| anyhow::anyhow!("writing the allocation shim: {e}"))
}

fn cache_dir() -> Result<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("neither XDG_CACHE_HOME nor HOME is set")?
        .join("instbench");
    std::fs::create_dir_all(&cache).with_context(|| format!("creating {}", cache.display()))?;
    Ok(cache)
}

fn write_shim(cache: &Path) -> Result<PathBuf> {
    // FNV-1a of the contents names the file, so another instbench version
    // writes its own.
    let hash = SHIM.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let path = cache.join(format!("alloc-{hash:016x}.so"));
    if std::fs::read(&path).is_ok_and(|bytes| bytes == SHIM) {
        return Ok(path);
    }
    let mut tmp = tempfile::NamedTempFile::new_in(cache)?;
    tmp.write_all(SHIM)?;
    tmp.persist(&path)?;
    Ok(path)
}

/// Runs `cmd` once with the allocation counter. With `region`, only the
/// allocations between the program's `start` and `stop` count.
pub fn run(cmd: &Command, region: bool, opts: &Options) -> Result<Counts> {
    let page = Arc::new(Page::new()?);
    let shim = shim_path()?;
    let (mut p, errors) = measure::process(&cmd.argv, cmd, opts)?;
    let preload = match cmd
        .env
        .get("LD_PRELOAD")
        .cloned()
        .or_else(|| std::env::var("LD_PRELOAD").ok())
    {
        Some(other) if !other.is_empty() => format!("{} {other}", shim.display()),
        _ => shim.display().to_string(),
    };
    let fd = page.fd.as_raw_fd();
    p.env("LD_PRELOAD", preload).env(ENV, fd.to_string());
    // SAFETY: fcntl on a descriptor this process owns; allowed between fork
    // and exec.
    unsafe {
        p.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    // In a region, the control thread adds up each start-to-stop span.
    let spans = Arc::new(Mutex::new((None::<Allocations>, Allocations::default())));
    let mut control = if region {
        let mut control = Control::new()?;
        let (page, spans) = (page.clone(), spans.clone());
        control.attach(
            &mut p,
            Box::new(move |on| {
                let now = page.read();
                let mut spans = spans.lock().unwrap();
                if on {
                    spans.0 = Some(now);
                } else if let Some(start) = spans.0.take() {
                    spans.1.add(now.since(start));
                }
                Ok(())
            }),
        )?;
        Some(control)
    } else {
        None
    };

    let child = p
        .spawn()
        .with_context(|| format!("starting `{}`", cmd.argv[0]))?;
    if let Some(control) = &mut control {
        control.close_child_ends();
    }
    let (status, max_rss_kib) = measure::wait_with_max_rss(child)?;
    let marks = match control {
        Some(control) => control.finish()?,
        None => 0,
    };
    measure::check_exit(status, &cmd.argv, errors)?;
    if page.attached() == 0 {
        bail!(
            "`{}` didn't load instbench's allocation counter: a statically linked program, \
             or one that clears LD_PRELOAD from its environment, can't be measured with --memory",
            cmd.argv.join(" ")
        );
    }
    let counted = if region {
        if marks == 0 {
            bail!(
                "`{}` marked no region: it must call instbench::region (or speak the INSTBENCH_CTL protocol)",
                cmd.argv.join(" ")
            );
        }
        spans.lock().unwrap().1
    } else {
        page.read()
    };
    Ok(Counts {
        values: [
            (Event::Allocs, counted.allocs),
            (Event::AllocBytes, counted.bytes),
        ]
        .into(),
        multiplexed: false,
        max_rss_kib: Some(max_rss_kib),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_adds_up_every_stripe() {
        let page = Page::new().unwrap();
        page.word(LINE_WORDS).store(3, Ordering::Relaxed);
        page.word(LINE_WORDS + 1).store(300, Ordering::Relaxed);
        page.word(5 * LINE_WORDS).store(2, Ordering::Relaxed);
        page.word(5 * LINE_WORDS + 1).store(20, Ordering::Relaxed);
        page.word(5 * LINE_WORDS + 2).store(1, Ordering::Relaxed);
        assert_eq!(
            page.read(),
            Allocations {
                allocs: 5,
                bytes: 320,
                frees: 1
            }
        );
        assert_eq!(page.word(0).load(Ordering::Relaxed), MAGIC);
        assert_eq!(page.attached(), 0);
    }

    #[test]
    fn the_layout_matches_the_shim() {
        let c = include_str!("../shim/alloc_shim.c");
        assert!(c.contains("#define STRIPES 64"), "STRIPES differs");
        assert!(c.contains(&format!("0x{MAGIC:x}ULL")), "MAGIC differs");
    }
}
