//! Compares codecs that take turns on one thread.
//!
//! A cell is rscodec at one level on one input. Its rival is the fastest configuration that writes no more bytes. A cell
//! without such a configuration has no score.
//!
//! One thread times one input. The least time of each configuration counts. After a first pass, and again after two rounds,
//! only the configurations that can still be the rival of a cell go on. An input with a cell more than 1% behind runs again
//! at seven more stack positions. The means of the eight times then give the gap.
//!
//! On x86-64 Linux, the time is the count of the core cycles in user mode, because the clock rate changes there.

use core::{hint::black_box, num::NonZero, time::Duration};
use std::{
    env,
    fs::File,
    io::Read as _,
    sync::{Mutex, PoisonError},
    thread,
    time::Instant,
};

const OURS: &str = "rscodec";
/// The rounds at one stack position end after this time, but have at least and at most these numbers.
const ROUNDS_TIME: Duration = Duration::from_millis(1500);
const ROUNDS_MIN: usize = 4;
const ROUNDS_MAX: usize = 25;
/// A pass that takes longer varies less. It has one round, and one pass in its turn. As cycles, this is about 25 ms.
const LONG_PASS: Duration = Duration::from_millis(100);

/// A codec at one level, on one input.
pub(crate) struct Entry {
    codec: &'static str,
    level: i32,
    /// The bytes that it writes, or zero when each rival competes.
    bytes: usize,
    /// Codes the whole input one time.
    pass: Box<dyn FnMut()>,
    /// The least time of a pass at each stack position.
    times: Vec<Duration>,
    live: bool,
}

impl Entry {
    /// `first` is the time of a pass that also checked the output.
    pub(crate) fn new(codec: &'static str, level: i32, bytes: usize, first: Duration, pass: Box<dyn FnMut()>) -> Self {
        Self {
            codec,
            level,
            bytes,
            pass,
            times: vec![first],
            live: true,
        }
    }

    fn last(&self) -> Duration {
        self.times[self.times.len() - 1]
    }

    /// The rivals of a cell that ran at each of its stack positions.
    fn rivals<'a>(&self, entries: &'a [Self]) -> impl Iterator<Item = &'a Self> {
        let (bytes, positions) = (self.bytes, self.times.len());
        let competes =
            move |rival: &&Self| rival.codec != OURS && rival.bytes <= bytes && rival.times.len() >= positions;
        entries.iter().filter(competes)
    }

    /// The fastest rival of a cell, and the time of the cell as a multiple of the time of that rival.
    fn fastest<'a>(&self, entries: &'a [Self]) -> Option<(&'a Self, f64)> {
        let time = |entry: &Self| entry.times[..self.times.len()].iter().sum::<Duration>();
        let rival = self.rivals(entries).min_by_key(|rival| time(rival))?;
        Some((rival, time(self).div_duration_f64(time(rival))))
    }
}

/// Keeps each cell that takes more than `behind` times the time of its rival, and each rival that can still be the fastest
/// one of such a cell. Its last time is at most a quarter and the `slack` more than that of the fastest one.
fn narrow(entries: &mut [Entry], behind: f64, slack: Duration) {
    let mut live = vec![false; entries.len()];
    for (at, ours) in entries.iter().enumerate().filter(|(_, entry)| entry.codec == OURS) {
        if let Some((fastest, ratio)) = ours.fastest(entries)
            && ratio > behind
        {
            live[at] = true;
            let limit = fastest.last().mul_f64(1.25) + slack;
            for (live, rival) in live.iter_mut().zip(&*entries) {
                *live |= rival.codec != OURS && rival.bytes <= ours.bytes && rival.last() <= limit;
            }
        }
    }
    for (entry, live) in entries.iter_mut().zip(live) {
        entry.live = live;
    }
}

/// The live configurations take turns. A turn of short passes has two of them, because the first one fills the caches again.
fn rounds(entries: &mut [Entry], clock: &mut Clock, rounds_min: usize, time: Duration) {
    let start = Instant::now();
    for round in 0..ROUNDS_MAX {
        let mut idle = true;
        for entry in entries.iter_mut().filter(|entry| entry.live) {
            let passes = match entry.last() > LONG_PASS {
                true if round > 0 => continue,
                true => 1,
                false => 2,
            };
            idle = false;
            for _ in 0..passes {
                let time = clock.time(&mut entry.pass);
                let at = entry.times.len() - 1;
                entry.times[at] = entry.times[at].min(time);
            }
        }
        if idle || (round + 1 >= rounds_min && start.elapsed() >= time) {
            return;
        }
    }
}

/// Calls `run` with the stack about 512 bytes lower for each step.
#[inline(never)]
fn lower(steps: usize, run: &mut dyn FnMut()) {
    let pad = [0_u8; 512];
    black_box(&pad);
    match steps.checked_sub(1) {
        Some(steps) => lower(steps, run),
        None => run(),
    }
    black_box(&pad);
}

fn time(entries: &mut [Entry], clock: &mut Clock) {
    // In its first pass, a codec also takes its memory and starts its threads.
    narrow(entries, 0.0, LONG_PASS);
    rounds(entries, clock, 2, Duration::ZERO);
    narrow(entries, 0.0, Duration::ZERO);
    rounds(entries, clock, ROUNDS_MIN - 2, ROUNDS_TIME);
    narrow(entries, 1.01, Duration::ZERO);
    if !entries.iter().any(|entry| entry.live) {
        return;
    }
    for position in 1..8 {
        for entry in entries.iter_mut().filter(|entry| entry.live) {
            entry.times.push(Duration::MAX);
        }
        lower(position, &mut || rounds(entries, clock, ROUNDS_MIN, ROUNDS_TIME));
    }
}

/// Counts the core cycles of its thread in user mode on x86-64 Linux, each as one nanosecond. Elsewhere it gives the time.
pub(crate) struct Clock(Option<File>);

impl Clock {
    pub(crate) fn time(&mut self, run: impl FnOnce()) -> Duration {
        let start = (Instant::now(), self.cycles());
        run();
        match (start.1, self.cycles()) {
            (Some(start), Some(end)) => Duration::from_nanos(end - start),
            _ => start.0.elapsed(),
        }
    }

    fn cycles(&mut self) -> Option<u64> {
        let mut count = [0; 8];
        self.0.as_mut()?.read_exact(&mut count).expect("the counter reads");
        Some(u64::from_ne_bytes(count))
    }
}

/// The counter of the core cycles of this thread.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[expect(unsafe_code, reason = "std has no call for the counters of Linux")]
fn counter() -> Option<File> {
    use std::os::fd::FromRawFd as _;
    unsafe extern "C" {
        fn syscall(number: core::ffi::c_long, ...) -> core::ffi::c_long;
    }
    // The first version of `perf_event_attr` has 64 bytes. Its zeros select the cycles. Bits 5 and 6 of the flags leave out
    // the kernel and the hypervisor.
    let mut attributes = [0_u64; 8];
    attributes[0] = 64 << 32;
    attributes[5] = 0b11 << 5;
    // SAFETY: `perf_event_open` reads the 64 bytes that the size in the attributes gives.
    let file = unsafe { syscall(298, &raw const attributes, 0_i32, -1_i32, -1_i32, 0_u64) };
    let file = i32::try_from(file).ok().filter(|&file| file >= 0);
    let file = file.expect("allow the counter with `sudo sysctl kernel.perf_event_paranoid=2`");
    // SAFETY: the kernel gave this descriptor, and nothing else has it.
    Some(unsafe { File::from_raw_fd(file) })
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn counter() -> Option<File> {
    None
}

/// An input: its name, and what makes its configurations on the thread that times them.
pub(crate) type Input = (String, Box<dyn FnOnce(&mut Clock) -> Vec<Entry> + Send>);

/// The inputs of one operation. A codec takes 1, 2, or 4 `threads`.
pub(crate) struct Group {
    pub(crate) name: &'static str,
    pub(crate) threads: usize,
    pub(crate) inputs: fn() -> Vec<Input>,
}

/// Compares the inputs whose `<group>/<input>` has one of the arguments of the process in it, or each input. `cargo test`
/// only makes and checks their configurations. The process takes each CPU that its affinity gives.
#[expect(clippy::print_stdout, reason = "the comparison writes its scores as CSV")]
pub(crate) fn compare(groups: &[Group]) {
    let mut names: Vec<String> = env::args().skip(1).collect();
    // `cargo bench` gives `--bench`, and `cargo test` does not.
    let timed = names.extract_if(.., |name| name == "--bench").count() > 0;
    let cpus = thread::available_parallelism().map_or(1, NonZero::get);
    let mut inputs: Vec<(usize, Input)> = Vec::new();
    for group in groups {
        let named = (group.inputs)()
            .into_iter()
            .map(|(input, make)| (format!("{}/{input}", group.name), make));
        inputs.extend(named.map(|input| (group.threads, input)));
    }
    inputs.retain(|(_, (input, _))| names.is_empty() || names.iter().any(|name| input.contains(name)));
    assert!(!inputs.is_empty(), "no `<group>/<input>` has one of {names:?} in it");
    println!("group,input,positions,rank,fastest_rival,gap_pct");
    for threads in [1, 2, 4] {
        let queue: Vec<_> = inputs.extract_if(.., |(count, _)| *count == threads).collect();
        let queue = Mutex::new(queue.into_iter());
        let work = || {
            // The counter of this thread does not count the work of the threads that a codec starts.
            let mut clock = Clock(if threads == 1 && timed { counter() } else { None });
            loop {
                let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                let Some((_, (input, make))) = next else { return };
                let mut entries = make(&mut clock);
                if timed {
                    time(&mut entries, &mut clock);
                    print!("{}", scores(&input.replacen('/', ",", 1), &entries));
                } else {
                    println!("{input}: checked {} configurations", entries.len());
                }
            }
        };
        thread::scope(|scope| {
            for _ in 0..(cpus / threads).max(1) {
                scope.spawn(work);
            }
        });
    }
}

/// A line for each cell. A win is faster than each rival at each stack position, and a loss is slower than one rival at each.
fn scores(input: &str, entries: &[Entry]) -> String {
    let mut lines = String::new();
    for ours in entries.iter().filter(|entry| entry.codec == OURS) {
        let Some((fastest, ratio)) = ours.fastest(entries) else {
            continue;
        };
        let positions = ours.times.len();
        let slowest = ours.times.iter().max();
        let rank = if ours
            .rivals(entries)
            .all(|rival| slowest < rival.times[..positions].iter().min())
        {
            "win"
        } else if ours
            .rivals(entries)
            .any(|rival| rival.times[..positions].iter().max() < ours.times.iter().min())
        {
            "loss"
        } else {
            "tie"
        };
        let (level, rival, rival_level, gap) = (ours.level, fastest.codec, fastest.level, 100.0 * (ratio - 1.0));
        lines += &format!("{input}-l{level},{positions},{rank},{rival}-l{rival_level},{gap:.3}\n");
    }
    lines
}
