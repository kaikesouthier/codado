//! Keeps one runaway command from taking the whole computer's memory, and codado with it.
//!
//! Every process tree codado starts (commands, background jobs, MCP and language servers) is known
//! here. A thread watches the memory the computer has left and stops the largest tree, but only when
//! almost nothing is left **and** that tree alone uses at least half the RAM, or all of them together
//! do (many agents building at once) and it is the largest ([`runaway`]). On
//! Windows each tree's job object also has a ceiling that follows what is left ([`ceiling`]), so a
//! jump between two looks fails inside the command and not in codado, whose own failed allocation
//! would end it. Ordinary heavy builds never meet either. `limits.memory_guard = false` turns it off.

use crate::process::TreeCore;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

const MIB: u64 = 1024 * 1024;

/// What the computer has, in bytes. `available` is what programs can still ask for: free commit on
/// Windows (RAM and page file), available RAM and free swap on Linux.
#[derive(Clone, Copy, Debug)]
pub struct Memory {
    pub ram: u64,
    pub available: u64,
}

/// What stays free for everything else: a twentieth of the RAM, from 512 MB to 2 GB.
pub(crate) fn reserve(ram: u64) -> u64 {
    (ram / 20).clamp(512 * MIB, 2048 * MIB)
}

/// The most a tree that uses `used` may have: what is left but the reserve, never under half the RAM.
fn ceiling(mem: Memory, used: u64) -> u64 {
    (mem.ram / 2).max(used.saturating_add(mem.available.saturating_sub(reserve(mem.ram))))
}

/// The tree to stop, if one has to be.
fn runaway(mem: Memory, used: &[u64]) -> Option<usize> {
    let r = reserve(mem.ram);
    if mem.available >= r + r / 2 {
        return None;
    }
    let (i, most) = used.iter().copied().enumerate().max_by_key(|(_, u)| *u)?;
    // Many at once: the largest makes room for the others. A small one would not.
    let together = used.iter().sum::<u64>() >= mem.ram / 2 && most >= mem.ram / 32;
    (most > 0 && (most >= mem.ram / 2 || together)).then_some(i)
}

pub(crate) fn size(bytes: u64) -> String {
    if bytes >= 1024 * MIB { format!("{:.1} GB", bytes as f64 / (1024 * MIB) as f64) } else { format!("{} MB", bytes / MIB) }
}

const ADVICE: &str = "Find what makes it use so much before running it again, or give it a limit of its own (node: --max-old-space-size=4096)";

fn stopped_note(mem: Memory, used: u64) -> String {
    let (ram, used_text) = (size(mem.ram), size(used));
    if used < mem.ram / 2 {
        return format!("stopped by codado: the computer was almost out of memory ({ram} of RAM) with several commands running, and this one was using the most ({used_text}). Run it again when fewer heavy commands run at once");
    }
    format!("stopped by codado: the computer was almost out of memory ({ram} of RAM) and this command was using {used_text}. {ADVICE}")
}

#[cfg(windows)]
pub(crate) fn ceiling_note(peak: u64) -> String {
    format!("out of memory: this command reached {}, about all the computer has left for it. {ADVICE}", size(peak))
}

#[derive(Default)]
struct Guard {
    trees: Vec<Weak<TreeCore>>,
    started: bool,
}

static GUARD: Mutex<Guard> = Mutex::new(Guard { trees: Vec::new(), started: false });
static ADDED: Condvar = Condvar::new();
static ON: AtomicBool = AtomicBool::new(true);
static FAKE: Mutex<Option<Memory>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `limits.memory_guard`, as the latest command saw it.
pub fn set_enabled(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

/// Tests: what the computer seems to have, instead of really filling its memory. `available` is
/// before what the trees here use, which is taken off at each look.
#[doc(hidden)]
pub fn pretend(mem: Option<Memory>) {
    *lock(&FAKE) = mem;
}

fn memory() -> Option<Memory> {
    let fake = *lock(&FAKE);
    fake.or_else(read_memory)
}

/// The RAM, and how much of it is free for programs to use (`crate::heavy`, whose commands use `used`
/// now). Not the page file: a build that lives in it takes the computer with it. `None` with the
/// guard off, or when it cannot be read.
pub(crate) fn free_ram(used: u64) -> Option<(u64, u64)> {
    if !ON.load(Ordering::Relaxed) {
        return None;
    }
    if let Some(fake) = *lock(&FAKE) {
        return Some((fake.ram, fake.available.saturating_sub(used)));
    }
    read_free_ram()
}

/// The ceiling a new tree starts with.
#[cfg(windows)]
pub(crate) fn first_ceiling() -> Option<u64> {
    if !ON.load(Ordering::Relaxed) {
        return None;
    }
    memory().map(|m| ceiling(m, 0))
}

/// Watches a new tree until it is gone.
pub(crate) fn watch(tree: &Arc<TreeCore>) {
    let mut g = lock(&GUARD);
    g.trees.push(Arc::downgrade(tree));
    if !g.started {
        g.started = std::thread::Builder::new().name("codado-memory".into()).spawn(run).is_ok();
    }
    ADDED.notify_one();
}

fn run() {
    let mut suspect = None;
    loop {
        let trees: Vec<Arc<TreeCore>> = {
            let mut g = lock(&GUARD);
            loop {
                g.trees.retain(|t| t.strong_count() > 0);
                if !g.trees.is_empty() {
                    break;
                }
                g = ADDED.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            g.trees.iter().filter_map(Weak::upgrade).collect()
        };
        let mem = memory();
        let pause = match mem {
            Some(mem) => {
                look(&trees, mem, &mut suspect);
                if mem.available < 4 * reserve(mem.ram) { 200 } else { 1_000 }
            }
            None => 5_000,
        };
        // Not held while asleep: the last owner of a tree ends it.
        drop(trees);
        std::thread::sleep(Duration::from_millis(pause));
    }
}

/// One look. A tree is stopped when two looks in a row name it: a page file that is just growing
/// makes room by the second one.
fn look(trees: &[Arc<TreeCore>], mem: Memory, suspect: &mut Option<u32>) {
    if !ON.load(Ordering::Relaxed) {
        *suspect = None;
        trees.iter().for_each(|t| t.set_ceiling(None));
        return;
    }
    // Reading every process of every tree is only worth it where it can matter.
    let near = mem.available < 4 * reserve(mem.ram);
    if !near && !cfg!(windows) {
        *suspect = None;
        return;
    }
    let used: Vec<u64> = trees.iter().map(|t| t.memory_used()).collect();
    let mut mem = mem;
    if lock(&FAKE).is_some() {
        mem.available = mem.available.saturating_sub(used.iter().sum());
    }
    for (t, u) in trees.iter().zip(&used) {
        t.set_ceiling(Some(ceiling(mem, *u)));
    }
    let Some(i) = runaway(mem, &used) else {
        *suspect = None;
        return;
    };
    let t = &trees[i];
    if suspect.replace(t.pid()) != Some(t.pid()) {
        return;
    }
    *suspect = None;
    tracing::warn!(pid = t.pid(), used = %size(used[i]), available = %size(mem.available), ram = %size(mem.ram), "stopped a program that was using up the computer's memory");
    t.stop_over_memory(stopped_note(mem, used[i]));
}

#[cfg(windows)]
fn read_memory() -> Option<Memory> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed POD out-parameter with its length set, as documented.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut m) != 0).then_some(Memory { ram: m.ullTotalPhys, available: m.ullAvailPageFile })
    }
}

#[cfg(windows)]
fn read_free_ram() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed POD out-parameter with its length set, as documented.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut m) != 0).then_some((m.ullTotalPhys, m.ullAvailPhys.min(m.ullAvailPageFile)))
    }
}

#[cfg(target_os = "linux")]
fn read_free_ram() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok());
    Some((kb("MemTotal:")? * 1024, kb("MemAvailable:")? * 1024))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read_free_ram() -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "linux")]
fn read_memory() -> Option<Memory> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok());
    Some(Memory { ram: kb("MemTotal:")? * 1024, available: (kb("MemAvailable:")? + kb("SwapFree:").unwrap_or(0)) * 1024 })
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read_memory() -> Option<Memory> {
    None
}

/// Memory of a process group, swapped-out pages included.
#[cfg(target_os = "linux")]
pub(crate) fn group_memory(pgid: u32) -> u64 {
    let Ok(dir) = std::fs::read_dir("/proc") else { return 0 };
    dir.flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())))
        .filter_map(|e| {
            let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
            // `pid (name) state ppid pgrp …`; the name may hold anything, a parenthesis too.
            let group: u32 = stat.rsplit_once(')')?.1.split_whitespace().nth(2)?.parse().ok()?;
            if group != pgid {
                return None;
            }
            let status = std::fs::read_to_string(e.path().join("status")).ok()?;
            Some(status.lines().filter_map(|l| l.strip_prefix("VmRSS:").or_else(|| l.strip_prefix("VmSwap:"))?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()).sum::<u64>() * 1024)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    const GB: u64 = 1024 * MIB;

    #[test]
    fn only_a_tree_with_half_the_ram_is_stopped_and_only_when_memory_is_nearly_gone() {
        let server = |available| Memory { ram: 12 * GB, available };
        // The case that ended codado: 12 GB of RAM, one command past 10 GB, nothing left.
        assert_eq!(runaway(server(500 * MIB), &[300 * MIB, 10 * GB, GB]), Some(1));
        // Large, but there is room.
        assert_eq!(runaway(server(3 * GB), &[10 * GB]), None);
        // No room, but not because of a command of codado's.
        assert_eq!(runaway(server(100 * MIB), &[2 * GB, 3 * GB]), None);
        assert_eq!(runaway(server(0), &[]), None);
    }

    #[test]
    fn a_ceiling_follows_what_is_left_and_is_never_under_half_the_ram() {
        let mem = |available| Memory { ram: 32 * GB, available };
        assert_eq!(ceiling(mem(40 * GB), 0), 40 * GB - reserve(32 * GB));
        assert_eq!(ceiling(mem(10 * GB), 20 * GB), 30 * GB - reserve(32 * GB));
        assert_eq!(ceiling(mem(0), GB), 16 * GB);
        assert_eq!(ceiling(mem(0), 20 * GB), 20 * GB);
        assert_eq!((reserve(4 * GB), reserve(32 * GB), reserve(256 * GB)), (512 * MIB, 32 * GB / 20, 2 * GB));
    }

    #[test]
    fn this_computers_memory_can_be_read() {
        if cfg!(any(windows, target_os = "linux")) {
            let m = read_memory().unwrap();
            assert!(m.ram > 256 * MIB && m.available > 0, "{m:?}");
        }
    }
}
