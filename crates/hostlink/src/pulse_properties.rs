//! What a connection may be called, whatever goes over it.

use super::*;
use proptest::prelude::*;

const STEP: Duration = Duration::from_millis(50);

/// A line that carries `rate` bytes a second each way and may go dead. The Host answers each
/// question behind everything that was sent before it.
struct Line {
    now: Instant,
    traffic: Traffic,
    pulse: Pulse,
    carried: Instant,
    /// When each answer comes, and what was sent before its question.
    answers: Vec<(Instant, u64)>,
    dead: bool,
    rate: u64,
}

impl Line {
    fn new(rate: u64) -> Self {
        let now = Instant::now();
        let (traffic, pulse) = (Traffic::new(now), Pulse::default());
        let (carried, answers) = (now, vec![]);
        Self {
            now,
            traffic,
            pulse,
            carried,
            answers,
            dead: false,
            rate,
        }
    }

    fn send(&mut self, bytes: usize) -> Instant {
        self.traffic.sent(bytes, self.now);
        let takes = Duration::from_micros(bytes as u64 * 1_000_000 / self.rate);
        self.carried = self.carried.max(self.now) + takes;
        self.carried
    }

    fn step(&mut self, watch: Watch) -> Sign {
        self.now += STEP;
        while !self.dead && self.answers.first().is_some_and(|it| it.0 <= self.now) {
            let (_, before) = self.answers.remove(0);
            self.traffic.heard = self.now;
            self.traffic.answered(before, self.now);
        }
        let (ask, sign) = self.pulse.look(self.now, self.traffic, watch, None, false);
        if ask {
            let before = self.traffic.total;
            let there = self.send(100);
            self.answers
                .push((there + Duration::from_millis(300), before));
        }
        sign
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A line that works is never called interrupted: not after an hour of silence, and not while
    /// it is slow and a large file is on it.
    #[test]
    fn a_working_line_is_never_interrupted(
        sends in prop::collection::vec((0u32..600, prop_oneof![1usize..200, 1usize..3_000_000]), 0..6),
        rate in 40_000u64..5_000_000,
        near in any::<bool>(),
    ) {
        let mut line = Line::new(rate);
        let watch = if near { Watch::Near } else { Watch::Far };
        for (pause, bytes) in sends {
            for _ in 0..pause { prop_assert_eq!(line.step(watch), Sign::Alive); }
            line.send(bytes);
        }
        for _ in 0..72_000 { prop_assert_eq!(line.step(watch), Sign::Alive); }
    }

    /// A line that goes silent without an end is shown after about three seconds and given up
    /// after about eight: at once when it is watched, through the Relay when a person types. That
    /// the window goes on sending changes nothing, nor does a large file that went over it before.
    #[test]
    fn a_dead_line_is_noticed(
        quiet in 40u32..3000,
        file in prop_oneof![Just(0usize), 1usize..200_000_000],
        near in any::<bool>(),
        sends in prop::collection::vec(1usize..500, 1..40),
    ) {
        let mut line = Line::new(200_000_000);
        let watch = if near { Watch::Near } else { Watch::Far };
        line.send(file);
        for _ in 0..quiet { line.step(watch); }
        line.dead = true;
        let from = line.now;
        let mut shown = None;
        let mut sends = sends.into_iter().cycle();
        while line.step(watch) != Sign::Gone {
            prop_assert!(line.now - from < Duration::from_secs(10));
            if !near {
                line.traffic.typed(line.now);
            }
            let bytes = sends.next().unwrap();
            if bytes % 3 == 0 {
                line.send(bytes);
            }
            if shown.is_none() && line.pulse.asked.is_some_and(|at| line.now - at >= INTERRUPTED) {
                shown = Some(line.now - from);
            }
        }
        let shown = shown.expect("it is shown before it is given up");
        prop_assert!(shown <= Duration::from_millis(3300), "{:?}", shown);
        prop_assert!(line.now - from <= Duration::from_millis(8300));
    }

    /// After a change of network a connection is asked at once, also when nobody looks at it. A
    /// computer that stood still is no silence of the Host.
    #[test]
    fn a_change_of_network_asks_and_a_standstill_does_not_count(still in 2u64..100_000, before in 0u32..120) {
        let mut line = Line::new(1_000_000);
        for _ in 0..100 { prop_assert_eq!(line.step(Watch::No), Sign::Alive); }
        line.pulse.check();
        line.step(Watch::No);
        prop_assert!(line.pulse.asked.is_some());
        line.now += Duration::from_secs(still);
        for _ in 0..200 { prop_assert_eq!(line.step(Watch::No), Sign::Alive); }
        line.dead = true;
        let mut lost = false;
        for n in 0..before {
            let sign = line.step(Watch::Near);
            prop_assert!(!lost || sign == Sign::Interrupted, "{}", n);
            lost = sign == Sign::Interrupted;
        }
        line.pulse.check();
        let from = line.now;
        prop_assert_eq!(line.step(Watch::No) == Sign::Alive, !lost);
        while line.step(Watch::No) != Sign::Gone {
            prop_assert!(line.now - from < Duration::from_secs(4));
        }
    }
}
