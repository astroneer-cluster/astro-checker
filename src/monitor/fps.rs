use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use serde::Serialize;

const WINDOW_SECONDS: u64 = 3600;
const MAX_SAMPLES: usize = 3600;
const RECENT: usize = 12;

#[derive(Clone, Copy, Serialize)]
pub(super) struct Sample {
    timestamp: DateTime<Utc>,
    pub(super) fps: f64,
    pub(super) online_players: usize,
}

#[derive(Clone, Serialize)]
pub(super) struct FpsSummary {
    window_seconds: u64,
    pub(super) sample_count: usize,
    pub(super) min_fps: Option<f64>,
    pub(super) average_fps: Option<f64>,
    pub(super) recent: Vec<Sample>,
}

impl Default for FpsSummary {
    fn default() -> Self {
        Self {
            window_seconds: WINDOW_SECONDS,
            sample_count: 0,
            min_fps: None,
            average_fps: None,
            recent: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct FpsHistory(VecDeque<(Instant, Sample)>);

impl FpsHistory {
    pub(super) fn record(
        &mut self,
        now: Instant,
        timestamp: DateTime<Utc>,
        fps: Option<f64>,
        players: Option<usize>,
    ) -> FpsSummary {
        while self
            .0
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= Duration::from_secs(WINDOW_SECONDS))
        {
            self.0.pop_front();
        }
        if let (Some(fps), Some(online_players)) = (fps, players)
            && fps.is_finite()
            && fps >= 0.0
            && online_players > 0
        {
            if self.0.len() == MAX_SAMPLES {
                self.0.pop_front();
            }
            self.0.push_back((
                now,
                Sample {
                    timestamp,
                    fps,
                    online_players,
                },
            ));
        }
        let sample_count = self.0.len();
        let mut mean = 0.0;
        let mut min_fps = None;
        for (index, (_, sample)) in self.0.iter().enumerate() {
            min_fps = Some(min_fps.map_or(sample.fps, |min: f64| min.min(sample.fps)));
            mean += (sample.fps - mean) / (index + 1) as f64;
        }
        FpsSummary {
            window_seconds: WINDOW_SECONDS,
            sample_count,
            min_fps,
            average_fps: (sample_count > 0).then_some(mean),
            recent: self
                .0
                .iter()
                .skip(sample_count.saturating_sub(RECENT))
                .map(|(_, sample)| *sample)
                .collect(),
        }
    }
}
