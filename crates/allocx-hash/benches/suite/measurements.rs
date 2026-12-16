//! Internal observation rows. A capability gap is not a numeric zero.
use allocx_bench::{Observation, Output, Stage, Workload};

pub(crate) struct Metric<'a> {
    key: &'a str,
    value: Option<usize>,
    unit: &'a str,
}

impl<'a> Metric<'a> {
    pub(crate) fn new(key: &'a str, value: usize, unit: &'a str) -> Self {
        Self::optional(key, Some(value), unit)
    }

    pub(crate) fn optional(key: &'a str, value: Option<usize>, unit: &'a str) -> Self {
        assert!(!key.is_empty() && !unit.is_empty());
        Self { key, value, unit }
    }

    fn observation(&self, stage: &'a str, index: usize) -> Observation<'a> {
        let reason = match self.value {
            Some(_) => "",
            None => "std does not expose physical slots or control storage",
        };
        Observation {
            stage,
            key: self.key,
            index: index as u64,
            value: self.value.map(|v| v as u128),
            unit: self.unit,
            quality: "exact",
            reason,
        }
    }
}

pub(crate) struct Series<'a> {
    output: &'a mut Output,
    work: &'a Workload<'a>,
    side: &'a str,
}

impl<'a> Series<'a> {
    pub(crate) fn new(output: &'a mut Output, work: &'a Workload<'a>, side: &'a str) -> Self {
        assert!(matches!(side, "candidate" | "reference"));
        assert!(matches!(
            work.lane,
            Stage::Space | Stage::Metrics | Stage::Structure
        ));
        Self { output, work, side }
    }

    pub(crate) fn emit(&mut self, stage: &str, readings: &[Metric<'_>]) {
        assert!(
            !readings.is_empty(),
            "empty measurement group for {}",
            self.work.id
        );
        for metric in readings {
            self.record(stage, 0, metric);
        }
    }

    pub(crate) fn record(&mut self, stage: &str, index: usize, metric: &Metric<'_>) {
        assert!(!stage.is_empty());
        if metric.value.is_none() {
            assert_eq!(self.side, "reference");
            assert!(matches!(metric.key, "physical" | "control"));
            assert_eq!(self.work.lane, Stage::Space);
        }
        let observation = metric.observation(stage, index);
        self.output
            .observation(self.work, self.side, observation)
            .expect("hash measurement");
    }

    pub(crate) fn check(&self, digest: u64) {
        assert_eq!(self.work.expected.digest, digest, "{}", self.work.id);
    }
}
