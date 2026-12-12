const BOOTSTRAP_RESAMPLES: usize = 10_000;

#[derive(Clone, Copy)]
pub(crate) struct PairedSample {
    pub(crate) std_ns: f64,
    pub(crate) allocx_ns: f64,
}

#[derive(Clone, Copy)]
pub(crate) struct ConfidenceInterval {
    pub(crate) low: f64,
    pub(crate) high: f64,
}

pub(crate) struct Statistics;

impl Statistics {
    pub(crate) fn next_random(state: &mut u64) -> u64 {
        // Xorshift has an absorbing zero state, so seed zero gets a deterministic nonzero stream.
        if *state == 0 {
            *state = 0x9e37_79b9_7f4a_7c15;
        }
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    pub(crate) fn bootstrap_resamples() -> usize {
        BOOTSTRAP_RESAMPLES
    }

    pub(crate) fn ratio(sample: PairedSample) -> f64 {
        sample.allocx_ns / sample.std_ns.max(1.0)
    }

    pub(crate) fn bootstrap_interval(samples: &[PairedSample], seed: u64) -> ConfidenceInterval {
        let mut random = seed;
        let mut medians = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
        let mut resample = Vec::with_capacity(samples.len());
        for _ in 0..BOOTSTRAP_RESAMPLES {
            resample.clear();
            for _ in samples {
                let index = Self::next_random(&mut random) as usize % samples.len();
                resample.push(Self::ratio(samples[index]));
            }
            medians.push(median_f64(&mut resample));
        }
        medians.sort_by(f64::total_cmp);
        let low_index = (BOOTSTRAP_RESAMPLES as f64 * 0.025) as usize;
        let high_index = (BOOTSTRAP_RESAMPLES as f64 * 0.975) as usize;
        ConfidenceInterval {
            low: medians[low_index],
            high: medians[high_index.min(medians.len() - 1)],
        }
    }

    pub(crate) fn crosses_gate(interval: ConfidenceInterval) -> bool {
        interval.low <= 1.05 && interval.high > 1.05
    }

    pub(crate) fn print_summary(
        workload: &str,
        samples: &[PairedSample],
        interval: ConfidenceInterval,
        gate_applicable: bool,
    ) {
        let mut std_values: Vec<f64> = samples.iter().map(|sample| sample.std_ns).collect();
        let mut allocx_values: Vec<f64> = samples.iter().map(|sample| sample.allocx_ns).collect();
        let mut ratios: Vec<f64> = samples.iter().copied().map(Self::ratio).collect();
        let std_median = median_f64(&mut std_values);
        let allocx_median = median_f64(&mut allocx_values);
        let ratio_median = median_f64(&mut ratios);
        let std_mad = median_deviation_f64(&std_values, std_median);
        let allocx_mad = median_deviation_f64(&allocx_values, allocx_median);
        let status = if !gate_applicable {
            "not-applicable"
        } else if interval.high <= 1.05 {
            "pass"
        } else if interval.low > 1.05 {
            "fail"
        } else {
            "unresolved"
        };
        println!(
            "summary,{workload},samples={},std_median_ns={std_median:.3},allocx_median_ns={allocx_median:.3},std_mad_ns={std_mad:.3},allocx_mad_ns={allocx_mad:.3},ratio_median={ratio_median:.6},ratio_bootstrap_95={:.6}..{:.6},status={status}",
            samples.len(),
            interval.low,
            interval.high
        );
    }

    pub(crate) fn print_reference_summary(workload: &str, name: &str, values: &[f64]) {
        let mut samples = values.to_vec();
        let median = median_f64(&mut samples);
        let deviation = median_deviation_f64(&samples, median);
        println!(
            "reference,{workload},{name},samples={},median_ns={median:.3},mad_ns={deviation:.3}",
            values.len()
        );
    }
}

fn median_f64(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

fn median_deviation_f64(values: &[f64], median: f64) -> f64 {
    let mut deviations: Vec<f64> = values.iter().map(|value| (value - median).abs()).collect();
    median_f64(&mut deviations)
}
