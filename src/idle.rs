//! One acquisition per idle window. Memory is held at the last observation
//! until the next sample. CPU deltas never cross an unload or process exit.

use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Point {
    pub elapsed_ms: f64,
    pub phase: &'static str,
    pub servers: usize,
    pub loaded_threads: usize,
    pub server_bytes: Option<u64>,
    pub process_cpu_ms: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Idle {
    pub elapsed_ms: f64,
    pub maintenance_ms: f64,
    pub blocked_ms: f64,
    pub triggered: bool,
    pub cpu_ms: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub mib_seconds: Option<f64>,
    pub retained_bytes: Option<u64>,
    pub loaded_threads: usize,
    #[serde(skip)]
    pub points: Vec<Point>,
}

impl Idle {
    pub fn from_points(points: Vec<Point>, target_ms: u64) -> Self {
        let last = points.last().expect("idle window always has endpoints");
        let mut cpu_ms = Some(0.0);
        let mut cpu_window = 0.0;
        let mut mib_seconds = Some(0.0);
        let mut maintenance_ms = 0.0;
        let mut blocked_ms = 0.0;
        let mut triggered = false;
        for pair in points.windows(2) {
            let (before, after) = (&pair[0], &pair[1]);
            let dt = after.elapsed_ms - before.elapsed_ms;
            mib_seconds = mib_seconds
                .zip(before.server_bytes)
                .map(|(total, bytes)| total + bytes as f64 / 1_048_576.0 * dt / 1000.0);
            if after.phase == "after-policy" {
                triggered = true;
                maintenance_ms = dt;
                blocked_ms = (after.elapsed_ms - target_ms as f64).max(0.0);
            } else {
                cpu_window += dt;
                cpu_ms = cpu_ms
                    .zip(before.process_cpu_ms)
                    .zip(after.process_cpu_ms)
                    .and_then(|((total, start), end)| {
                        (end >= start).then_some(total + end - start)
                    });
            }
        }
        let cpu_ms = cpu_ms.filter(|_| target_ms > 0 && cpu_window >= 1.);
        Self {
            elapsed_ms: last.elapsed_ms,
            maintenance_ms,
            blocked_ms,
            triggered,
            cpu_ms,
            cpu_pct: cpu_ms.map(|v| 100. * v / cpu_window),
            mib_seconds,
            retained_bytes: last.server_bytes,
            loaded_threads: last.loaded_threads,
            points,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(elapsed_ms: f64, phase: &'static str, bytes: u64, cpu: f64) -> Point {
        Point {
            elapsed_ms,
            phase,
            servers: usize::from(bytes > 0),
            loaded_threads: 0,
            server_bytes: Some(bytes),
            process_cpu_ms: Some(cpu),
        }
    }

    #[test]
    fn exit_does_not_create_negative_cpu_time() {
        let gap = Idle::from_points(
            vec![
                point(0., "start", 1048576, 50.),
                point(500., "before-policy", 2097152, 60.),
                point(600., "after-policy", 0, 0.),
                point(1100., "end", 0, 0.),
            ],
            1100,
        );
        assert_eq!(gap.cpu_ms, Some(10.));
        assert_eq!(gap.cpu_pct, Some(1.));
        assert_eq!(gap.mib_seconds, Some(0.7));
        assert_eq!(gap.maintenance_ms, 100.);
        assert_eq!(gap.blocked_ms, 0.);
    }

    #[test]
    fn a_missing_reading_is_not_a_zero_and_policy_overrun_is_visible() {
        let mut missing = point(0., "before-policy", 0, 0.);
        missing.server_bytes = None;
        let gap = Idle::from_points(vec![missing, point(100., "after-policy", 0, 0.)], 70);
        assert_eq!(gap.mib_seconds, None);
        assert_eq!(gap.cpu_pct, None);
        assert_eq!(gap.blocked_ms, 30.);
    }
}
