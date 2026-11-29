//! The speed limits shared by every transfer job of every session, one for downloads
//! and one for uploads, and the count of bytes moved each way (for the speed the status
//! bar shows).
//!
//! Each limit is a "token bucket": an allowance of bytes that fills at the limit's rate,
//! up to half a second's worth. Every chunk a copy reads is taken from it; when that
//! leaves the allowance below zero, the copy waits until the rate has filled it back
//! (the allowance owes bytes, so copies reading at the same time share the rate between
//! them). Changing a limit takes effect from the next chunk.
//!
//! A copy from a server (to this computer or to another server) is a download: its
//! bytes come in. A copy from this computer to a server is an upload.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Most of a limit's allowance kept while nothing is copied, in seconds of its rate:
/// a copy starting after a pause may go this far ahead of the rate.
const BURST_SECONDS: f64 = 0.5;

/// Smallest chunk a limited copy reads (see [`Bandwidth::chunk`]).
const MIN_CHUNK: usize = 16 * 1024;

/// How far back the speed shown is averaged, so one fast chunk isn't shown as a burst.
const SPEED_WINDOW: Duration = Duration::from_secs(3);

/// Which way a copy's bytes go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// From a server: to this computer, or to another server.
    Down,
    /// From this computer to a server.
    Up,
}

/// The two limits and the byte counts.
#[derive(Debug, Default)]
pub struct Bandwidth {
    down: Lane,
    up: Lane,
}

/// One direction's limit and count.
#[derive(Debug, Default)]
struct Lane {
    /// Most bytes a second; 0 for no limit.
    limit: AtomicU64,
    /// Bytes moved this way since the app started.
    moved: AtomicU64,
    /// The allowance, while there is a limit.
    bucket: Mutex<Option<Bucket>>,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    /// Bytes that may still move now; below zero, bytes already moved ahead of the rate.
    balance: f64,
    /// When the balance was last brought up to date.
    at: Instant,
}

impl Bandwidth {
    /// No limits, nothing moved yet.
    pub fn new() -> Self {
        Self::default()
    }

    fn lane(&self, direction: Direction) -> &Lane {
        match direction {
            Direction::Down => &self.down,
            Direction::Up => &self.up,
        }
    }

    /// Set one direction's limit; takes effect from the next chunk copied.
    ///
    /// # Arguments
    ///
    /// * `direction` - Downloads or uploads
    /// * `bytes_per_second` - The most, or `None` for no limit
    pub fn set_limit(&self, direction: Direction, bytes_per_second: Option<u64>) {
        let lane = self.lane(direction);
        lane.limit
            .store(bytes_per_second.unwrap_or(0), Ordering::Relaxed);
        // A new limit starts from an empty allowance: what was owed at the old rate
        // would make the first wait at the new one too long, or too short.
        if let Ok(mut bucket) = lane.bucket.lock() {
            *bucket = None;
        }
    }

    /// One direction's limit, in bytes a second (`None`: no limit).
    pub fn limit(&self, direction: Direction) -> Option<u64> {
        match self.lane(direction).limit.load(Ordering::Relaxed) {
            0 => None,
            limit => Some(limit),
        }
    }

    /// Bytes moved each way since the app started: (downloaded, uploaded).
    pub fn moved(&self) -> (u64, u64) {
        (
            self.down.moved.load(Ordering::Relaxed),
            self.up.moved.load(Ordering::Relaxed),
        )
    }

    /// How much a copy should read at a time, at most `usual`: under a low limit a
    /// quarter of a second's worth, so its progress moves smoothly instead of in long
    /// jumps.
    pub(super) fn chunk(&self, direction: Option<Direction>, usual: usize) -> usize {
        match direction.and_then(|direction| self.limit(direction)) {
            None => usual,
            Some(limit) => usize::try_from(limit / 4)
                .unwrap_or(usual)
                .clamp(MIN_CHUNK.min(usual), usual),
        }
    }

    /// Count `bytes` just read, and say how long the copy should wait before reading
    /// more to keep within the limit.
    ///
    /// # Arguments
    ///
    /// * `direction` - Which way they went; `None` (this computer to itself) is not
    ///   limited or counted
    /// * `bytes` - How many were read
    /// * `now` - The time now
    pub(super) fn charge(
        &self,
        direction: Option<Direction>,
        bytes: u64,
        now: Instant,
    ) -> Duration {
        let Some(direction) = direction else {
            return Duration::ZERO;
        };
        let lane = self.lane(direction);
        lane.moved.fetch_add(bytes, Ordering::Relaxed);
        let limit = lane.limit.load(Ordering::Relaxed);
        if limit == 0 {
            return Duration::ZERO;
        }
        let Ok(mut bucket) = lane.bucket.lock() else {
            return Duration::ZERO;
        };
        // `as f64`: rates and byte counts this large lose nothing that matters.
        let rate = limit as f64;
        let mut current = bucket.unwrap_or(Bucket {
            balance: 0.0,
            at: now,
        });
        let since = now.saturating_duration_since(current.at).as_secs_f64();
        current.balance = (current.balance + rate * since).min(rate * BURST_SECONDS);
        current.at = now;
        current.balance -= bytes as f64;
        *bucket = Some(current);
        if current.balance >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-current.balance / rate)
        }
    }

    /// Count `bytes` just read and wait, if the limit asks for it.
    pub(super) async fn take(&self, direction: Option<Direction>, bytes: u64) {
        let wait = self.charge(direction, bytes, Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// The speed each way now, and the fastest seen: fed [`Bandwidth::moved`] about once a
/// second.
#[derive(Debug, Default)]
pub struct SpeedWatch {
    /// The counts of the last few seconds, oldest first.
    samples: VecDeque<(Instant, u64, u64)>,
    /// The fastest speeds seen each way, bytes a second.
    fastest: (u64, u64),
}

/// The speeds a [`SpeedWatch`] measured, bytes a second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Speeds {
    /// Downloading now.
    pub down: u64,
    /// Uploading now.
    pub up: u64,
    /// The fastest download speed seen.
    pub fastest_down: u64,
    /// The fastest upload speed seen.
    pub fastest_up: u64,
}

impl SpeedWatch {
    /// A watch that remembers these fastest speeds from before (bytes a second), for
    /// instance from the last time the app ran.
    pub fn remembering(fastest_down: u64, fastest_up: u64) -> Self {
        Self {
            samples: VecDeque::new(),
            fastest: (fastest_down, fastest_up),
        }
    }

    /// Note the counts at `now` and measure the speeds over the last few seconds.
    ///
    /// # Arguments
    ///
    /// * `moved` - [`Bandwidth::moved`] now
    /// * `now` - The time now
    pub fn sample(&mut self, moved: (u64, u64), now: Instant) -> Speeds {
        self.samples.push_back((now, moved.0, moved.1));
        // Keep one sample at or before the window's start, to measure from.
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|&(at, ..)| now.saturating_duration_since(at) >= SPEED_WINDOW)
        {
            self.samples.pop_front();
        }
        let (down, up) = match self.samples.front() {
            Some(&(at, down, up)) if at < now => {
                let seconds = now.saturating_duration_since(at).as_secs_f64();
                let per_second = |bytes: u64| (bytes as f64 / seconds).round() as u64;
                (
                    per_second(moved.0.saturating_sub(down)),
                    per_second(moved.1.saturating_sub(up)),
                )
            }
            _ => (0, 0),
        };
        // Only a full window counts as the fastest: just after starting, a copy can
        // show a burst its connection doesn't keep up.
        let full = self
            .samples
            .front()
            .is_some_and(|&(at, ..)| now.saturating_duration_since(at) >= SPEED_WINDOW);
        if full {
            self.fastest = (self.fastest.0.max(down), self.fastest.1.max(up));
        }
        Speeds {
            down,
            up,
            fastest_down: self.fastest.0,
            fastest_up: self.fastest.1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn without_a_limit_nothing_waits_but_bytes_are_counted() {
        let bandwidth = Bandwidth::new();
        let now = Instant::now();
        assert_eq!(
            bandwidth.charge(Some(Direction::Down), 10 * MIB, now),
            Duration::ZERO
        );
        assert_eq!(
            bandwidth.charge(Some(Direction::Up), MIB, now),
            Duration::ZERO
        );
        assert_eq!(bandwidth.charge(None, MIB, now), Duration::ZERO);
        assert_eq!(bandwidth.moved(), (10 * MIB, MIB));
    }

    #[test]
    fn a_limit_keeps_the_rate_over_time() {
        let bandwidth = Bandwidth::new();
        bandwidth.set_limit(Direction::Down, Some(MIB));
        let start = Instant::now();
        // Copy 10 MiB in 256 KiB chunks, each read when the wait before it is over.
        let mut now = start;
        for _ in 0..40 {
            now += bandwidth.charge(Some(Direction::Down), 256 * 1024, now);
        }
        let took = now.duration_since(start).as_secs_f64();
        assert!(
            (9.9..=10.1).contains(&took),
            "10 MiB at 1 MiB/s took {took} s"
        );
    }

    #[test]
    fn copies_at_the_same_time_share_the_rate() {
        let bandwidth = Bandwidth::new();
        bandwidth.set_limit(Direction::Down, Some(MIB));
        let start = Instant::now();
        // Two copies each read 1 MiB at once: together they owe 2 MiB, so the second
        // waits about two seconds.
        let first = bandwidth.charge(Some(Direction::Down), MIB, start);
        let second = bandwidth.charge(Some(Direction::Down), MIB, start);
        assert!((0.9..=1.1).contains(&first.as_secs_f64()), "{first:?}");
        assert!((1.9..=2.1).contains(&second.as_secs_f64()), "{second:?}");
    }

    #[test]
    fn the_directions_have_their_own_limits() {
        let bandwidth = Bandwidth::new();
        bandwidth.set_limit(Direction::Up, Some(MIB));
        let now = Instant::now();
        assert_eq!(
            bandwidth.charge(Some(Direction::Down), 4 * MIB, now),
            Duration::ZERO
        );
        assert!(bandwidth.charge(Some(Direction::Up), 4 * MIB, now) > Duration::from_secs(3));
    }

    #[test]
    fn an_idle_allowance_lets_only_a_short_burst_through() {
        let bandwidth = Bandwidth::new();
        bandwidth.set_limit(Direction::Down, Some(MIB));
        let start = Instant::now();
        // A new allowance starts empty: even the first byte is paced.
        assert!(!bandwidth.charge(Some(Direction::Down), 1, start).is_zero());
        // A minute idle saves up half a second's worth, not a minute's (less the byte).
        let later = start + Duration::from_secs(60) + Duration::from_millis(1);
        assert!(
            bandwidth
                .charge(Some(Direction::Down), MIB / 2, later)
                .is_zero()
        );
        assert!(
            !bandwidth
                .charge(Some(Direction::Down), MIB / 4, later)
                .is_zero()
        );
    }

    #[test]
    fn removing_the_limit_stops_the_waiting() {
        let bandwidth = Bandwidth::new();
        bandwidth.set_limit(Direction::Down, Some(MIB));
        let now = Instant::now();
        assert!(
            !bandwidth
                .charge(Some(Direction::Down), 4 * MIB, now)
                .is_zero()
        );
        bandwidth.set_limit(Direction::Down, None);
        assert!(
            bandwidth
                .charge(Some(Direction::Down), 4 * MIB, now)
                .is_zero()
        );
        assert_eq!(bandwidth.limit(Direction::Down), None);
    }

    #[test]
    fn a_low_limit_reads_smaller_chunks() {
        let bandwidth = Bandwidth::new();
        let usual = 256 * 1024;
        assert_eq!(bandwidth.chunk(Some(Direction::Down), usual), usual);
        bandwidth.set_limit(Direction::Down, Some(200 * 1024));
        assert_eq!(bandwidth.chunk(Some(Direction::Down), usual), 50 * 1024);
        bandwidth.set_limit(Direction::Down, Some(1024));
        assert_eq!(bandwidth.chunk(Some(Direction::Down), usual), MIN_CHUNK);
        // Uploads and copies on this computer keep the usual size.
        assert_eq!(bandwidth.chunk(Some(Direction::Up), usual), usual);
        assert_eq!(bandwidth.chunk(None, usual), usual);
    }

    #[test]
    fn the_speed_is_averaged_and_the_fastest_kept() {
        let mut watch = SpeedWatch::remembering(0, 0);
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        assert_eq!(watch.sample((0, 0), at(0)).down, 0);
        // 2 MiB a second, steadily.
        for second in 1..=5 {
            let speeds = watch.sample((2 * MIB * second, 0), at(second));
            assert_eq!(speeds.down, 2 * MIB);
        }
        assert_eq!(watch.sample((10 * MIB, 0), at(6)).fastest_down, 2 * MIB);
        // Stopped: the speed falls, the fastest stays.
        let speeds = watch.sample((10 * MIB, 0), at(10));
        assert_eq!((speeds.down, speeds.fastest_down), (0, 2 * MIB));
    }

    #[test]
    fn a_burst_at_the_start_is_not_the_fastest() {
        let mut watch = SpeedWatch::remembering(MIB, 0);
        let start = Instant::now();
        watch.sample((0, 0), start);
        // 50 MiB in the first second (a buffer filling), then nothing.
        let speeds = watch.sample((50 * MIB, 0), start + Duration::from_secs(1));
        assert_eq!(speeds.down, 50 * MIB);
        assert_eq!(speeds.fastest_down, MIB);
    }
}
