//! Many agents building at once: a heavy command (a build, a test suite) starts when there is
//! memory for it beside the heavy ones already running, whichever session they belong to.
//!
//! The memory guard (`memguard`) only ends a command once the memory is gone, and it does not see
//! the usual case at all: many medium builds, none of them large, that together push the computer
//! into its page file. Here they wait instead: first come first served, never refused, and only while the memory really is
//! short, so with room nobody waits. Short or not, one starts every [`LONGEST`]. A
//! command the list does not know starts at once, as always. `limits.memory_guard = false` turns
//! this off too.

use crate::memguard;
use crate::process::{ProcessTree, TreeCore};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

const GIB: u64 = 1024 * 1024 * 1024;
/// After this long without a start the first in the line starts whatever the memory looks like: one that
/// hangs holds nobody up for ever.
const LONGEST: Duration = Duration::from_secs(600);
/// A heavy command takes what it needs within this time; later its real use is all that counts.
const GROWS_FOR: Duration = Duration::from_secs(90);
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// What a heavy command may still come to need.
fn need(ram: u64) -> u64 {
    (ram / 16).clamp(GIB, 2 * GIB)
}

/// Whether another heavy command fits. `running`: what each one running takes now, and for how long
/// it has been running.
fn fits(ram: u64, free: u64, running: &[(u64, Duration)]) -> bool {
    let n = need(ram);
    let to_come: u64 = running.iter().filter(|(_, age)| *age < GROWS_FOR).map(|(used, _)| n.saturating_sub(*used)).sum();
    running.is_empty() || free >= to_come + n + memguard::reserve(ram)
}

/// Commands that take gigabytes, at the start of a command line or of one of its parts. Not the ones
/// that stay (dev servers, watchers): they would count as starting for nothing.
static HEAVY: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?xi)
        (?: ^ | [;&|\n(] ) \s*
        (?: (?: [a-z_][a-z0-9_]*=\S* | time | nice | env | sudo | timeout \s+ \S+ ) \s+ )*
        (?: \S* [/\\] )?
        (?:
            cargo (?:\.exe)? (?: \s+ \+\S+ )? \s+ (?: b | build | t | test | c | check | clippy | bench | doc | install | nextest | r | run )
          | (?: npm | pnpm | yarn | bun ) (?:\.cmd|\.exe)? (?: \s+ -\S+ (?: \s+ [^\s-]\S*[/\\]\S* )? )* \s+ (?: run \s+ )? (?: build | test | dist | package | typecheck ) [\w:.-]*
          | (?: (?: npx | bunx | pnpm \s+ exec | yarn ) (?: \s+ -\S+ )* \s+ )?
            (?: tsc | webpack | rollup | vitest | jest | electron-builder | (?: vite | next | nuxt | turbo | nx | astro | ng ) \s+ (?: run \s+ )? build | playwright \s+ test )
          | (?: gradle | gradlew | mvn | mvnw | msbuild | ninja | make | nmake | sbt | rustc | xcodebuild ) (?:\.exe|\.bat|\.cmd)?
          | cmake (?:\.exe)? \s+ --build
          | dotnet (?:\.exe)? \s+ (?: build | test | publish | pack )
          | go (?:\.exe)? \s+ (?: build | test | vet | install )
          | (?: swift | flutter | bazel ) \s+ (?: build | test )
          | docker (?:\.exe)? \s+ (?: compose \s+ | buildx \s+ )? build
        )
        (?: $ | [\s;&|)] )",
    )
    .expect("a valid pattern")
});

/// Whether `command` is a build or a test suite, as far as its words tell.
pub(crate) fn is_heavy(command: &str) -> bool {
    let stays = |w: &str| matches!(w.trim_matches(['"', '\'']), "--watch" | "--watchAll" | "watch" | "serve" | "dev" | "--version" | "--help");
    HEAVY.find_iter(command).any(|m| {
        let part = command[m.start()..].trim_start_matches([';', '&', '|', '\n', '(', ' ']);
        let part = part.split([';', '&', '|', '\n']).next().unwrap_or_default();
        !part.split_whitespace().any(stays)
    })
}

struct Running {
    id: u64,
    /// `None` until it has started.
    tree: Option<Weak<TreeCore>>,
    since: Instant,
}

struct Heavy {
    next: u64,
    line: Vec<u64>,
    running: Vec<Running>,
    /// When one last left the line to start.
    moved: Option<Instant>,
}

static ALL: Mutex<Heavy> = Mutex::new(Heavy { next: 0, line: Vec::new(), running: Vec::new(), moved: None });

fn lock() -> MutexGuard<'static, Heavy> {
    ALL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A heavy command's place: in the line, then among the running ones until its processes are gone.
/// Dropped before it has started, the command is out of both.
pub(crate) struct Place {
    id: u64,
    asked: Instant,
    started: bool,
}

impl Place {
    /// At the end of the line.
    pub fn ask() -> Self {
        let mut all = lock();
        all.next += 1;
        let id = all.next;
        all.line.push(id);
        Self { id, asked: Instant::now(), started: false }
    }

    /// Whether the command may start: it is the first in the line, and its memory fits. It counts as
    /// running from then on.
    pub fn may_start(&self) -> bool {
        let trees: Vec<(Option<Arc<TreeCore>>, Instant)> = {
            let mut all = lock();
            if all.line.first() != Some(&self.id) {
                return !all.line.contains(&self.id);
            }
            all.running.retain(|r| r.tree.as_ref().is_none_or(|t| t.strong_count() > 0));
            all.running.iter().map(|r| (r.tree.as_ref().and_then(Weak::upgrade), r.since)).collect()
        };
        // Measured outside the lock: reading a tree's memory takes a moment.
        let running: Vec<(u64, Duration)> =
            trees.iter().filter(|(t, _)| t.as_ref().is_none_or(|t| t.has_live_processes())).map(|(t, since)| (t.as_ref().map_or(0, |t| t.memory_used()), since.elapsed())).collect();
        let used = running.iter().map(|(u, _)| u).sum();
        let room = match memguard::free_ram(used) {
            Some((ram, free)) => fits(ram, free, &running),
            None => true,
        };
        let mut all = lock();
        // Counted from the last start: those that waited as long behind it do not all follow at once.
        let waited = all.moved.map_or(self.asked, |m| m.max(self.asked)).elapsed();
        if !room && waited < LONGEST {
            return false;
        }
        let now = Instant::now();
        all.line.retain(|i| *i != self.id);
        all.moved = Some(now);
        all.running.push(Running { id: self.id, tree: None, since: now });
        true
    }

    /// Resolves when the command may start. Dropping the future keeps the place in the line.
    pub async fn wait(&self) {
        while !self.may_start() {
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    pub fn waited(&self) -> Duration {
        self.asked.elapsed()
    }

    /// The command runs: it counts for as long as its processes do.
    pub fn started(mut self, tree: &ProcessTree) {
        self.started = true;
        let (tree, since) = (Some(Arc::downgrade(tree.core())), Instant::now());
        let mut all = lock();
        match all.running.iter_mut().find(|r| r.id == self.id) {
            Some(r) => (r.tree, r.since) = (tree, since),
            None => all.running.push(Running { id: self.id, tree, since }),
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut all = lock();
        all.line.retain(|id| *id != self.id);
        if !self.started {
            all.running.retain(|r| r.id != self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_test_suites_are_heavy_and_nothing_else_is() {
        for c in [
            "cargo build --release",
            "cargo +nightly nextest run -p x",
            "cd app && RUSTFLAGS=-g cargo test 2>&1 | tail -5",
            "npm run build",
            "npm --prefix apps/desktop run typecheck",
            "npm test",
            "pnpm build:web",
            "npx tsc --noEmit -p .",
            "npx vite build",
            "./gradlew assembleRelease",
            "make -j8",
            "cmake --build build",
            "dotnet test",
            "go test ./...",
            "git pull; docker compose build",
            "timeout 300 cargo clippy",
        ] {
            assert!(is_heavy(c), "{c}");
        }
        for c in [
            "cargo --version",
            "cargo metadata",
            "cargo fmt",
            "git commit -m 'make build faster'",
            "grep -rn 'cargo build' docs",
            "npm run dev",
            "npm install left-pad",
            "npx vitest --watch",
            "npx tsc -p . --watch",
            "npx vite",
            "ls makefiles",
            "cat Makefile",
            "echo go test",
            "docker ps",
            "python build.py",
        ] {
            assert!(!is_heavy(c), "{c}");
        }
    }

    #[test]
    fn another_one_starts_only_where_its_memory_fits_beside_the_others() {
        let (new, old) = (Duration::from_secs(1), GROWS_FOR);
        assert!(fits(32 * GIB, 0, &[]), "alone it always starts");
        // 9 GB free of 32: three builds started together, not four.
        assert!(fits(32 * GIB, 9 * GIB, &[(0, new); 2]));
        assert!(!fits(32 * GIB, 9 * GIB, &[(0, new); 3]));
        // What they took is gone from the free memory already; what they never took is not held back for ever.
        assert!(fits(32 * GIB, 4 * GIB, &[(2 * GIB, new); 3]));
        assert!(fits(32 * GIB, 4 * GIB, &[(0, old); 3]));
        assert!(fits(128 * GIB, 100 * GIB, &[(0, new); 31]), "with room, 32 at once");
    }

    /// The line is one for the whole process: all of it in one test, which has the process to itself.
    #[test]
    fn the_line_moves_one_at_a_time_and_every_started_one_counts() {
        if codado_testkit::rerun_in_own_process() {
            return;
        }
        memguard::pretend(Some(memguard::Memory { ram: 32 * GIB, available: 0 }));
        let first = Place::ask();
        assert!(first.may_start(), "alone it always starts");
        let Some(long_ago) = Instant::now().checked_sub(LONGEST * 2) else { return };
        let mut others: Vec<Place> = (0..3).map(|_| Place::ask()).collect();
        for p in &mut others {
            p.asked = long_ago;
        }
        assert!(!others[0].may_start(), "one has just started");
        lock().moved = Some(long_ago);
        assert!(!others[1].may_start(), "not the first");
        assert!(others[0].may_start(), "ten minutes without a start");
        assert!(!others[1].may_start() && !others[2].may_start(), "the others do not follow at once");
        drop(others);
        drop(first);
        assert!(lock().line.is_empty() && lock().running.is_empty());

        // Started without waiting for its turn: the next one still sees it.
        let hurried = Place::ask();
        hurried.started(&ProcessTree::for_test());
        assert!(lock().line.is_empty());
        assert_eq!(lock().running.len(), 1);
    }
}
