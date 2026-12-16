//! Which Quectel module is fitted, and what the driver needs to know about it.
//!
//! See ADR-0002 (`docs/decisions/architecture/0002-quectel-module-detection.md`).

use heapless::Vec;

use super::DEFAULT_BAUDRATE;

/// A Quectel module, identified from the model line of `ATI`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Module {
    /// EC21, any region variant
    Ec21,
    /// EC25, any region variant
    Ec25,
    /// EG915N, any region variant
    Eg915n,
    /// Another EG915 model (EG915U, EG915Q, ...). Runs with fallback parameters.
    Eg915,
    /// A model the driver does not know. It runs with fallback parameters.
    Other,
}

/// The baud rates the driver uses, on every module and host, slowest first. The
/// SL modem spec: 115200 and 921600, optionally 3000000. A fixed set keeps finding
/// the rate short.
pub(crate) const BAUDRATES: [u32; 3] = [DEFAULT_BAUDRATE, 921_600, MAX_BAUDRATE];

/// The fastest rate of [`BAUDRATES`].
pub(crate) const MAX_BAUDRATE: u32 = 3_000_000;

/// What the driver does differently per module. Facts of the module, not of the host.
pub(crate) struct ModuleParams {
    /// The fastest rate of [`BAUDRATES`] the module supports.
    pub max_baudrate: u32,
}

impl Module {
    /// Every module the driver supports
    pub const SUPPORTED: &'static [Module] = &[Module::Ec21, Module::Ec25, Module::Eg915n];

    /// Every supported module, and an unknown one with fallback parameters: a host
    /// that takes any card, so a new card can still come online and get the
    /// update that adds its module.
    pub const ANY: &'static [Module] = &[
        Module::Ec21,
        Module::Ec25,
        Module::Eg915n,
        Module::Eg915,
        Module::Other,
    ];

    /// Map a model line such as `EC21-E` or `EG915N`.
    pub fn from_model(model: &str) -> Self {
        let starts_with = |prefix: &str| {
            model
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        };
        if starts_with("EC21") {
            Module::Ec21
        } else if starts_with("EC25") {
            Module::Ec25
        } else if starts_with("EG915N") {
            Module::Eg915n
        } else if starts_with("EG915") {
            Module::Eg915
        } else {
            Module::Other
        }
    }

    pub(crate) const fn params(self) -> ModuleParams {
        match self {
            Module::Ec21 | Module::Ec25 => ModuleParams {
                max_baudrate: 3_000_000,
            },
            // The EG91xN AT manual: 921600. Other documents name 1 Mbaud, which
            // failed on a test host.
            Module::Eg915n => ModuleParams {
                max_baudrate: 921_600,
            },
            Module::Eg915 | Module::Other => ModuleParams {
                max_baudrate: DEFAULT_BAUDRATE,
            },
        }
    }

    /// The fastest rate to switch to: within the module's and the host's maximum,
    /// and not one that failed before.
    pub(crate) fn best_baudrate(self, host_max: u32, failed: &[u32]) -> u32 {
        let max = self.params().max_baudrate.min(host_max);
        BAUDRATES
            .iter()
            .rev()
            .copied()
            .find(|rate| *rate <= max && !failed.contains(rate))
            .unwrap_or(DEFAULT_BAUDRATE)
    }
}

/// Baud rates to probe, in order: the last one that worked, then [`BAUDRATES`].
pub(crate) fn probe_rates(last: Option<u32>) -> Vec<u32, 4> {
    let mut rates = Vec::new();
    for rate in last.into_iter().chain(BAUDRATES) {
        if !rates.contains(&rate) {
            let _ = rates.push(rate);
        }
    }
    rates
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn model_lines() {
        assert_eq!(Module::from_model("EC21-E"), Module::Ec21);
        assert_eq!(Module::from_model("EC25"), Module::Ec25);
        assert_eq!(Module::from_model("EG915N"), Module::Eg915n);
        assert_eq!(Module::from_model("eg915n-ea"), Module::Eg915n);
        assert_eq!(Module::from_model("EG915U"), Module::Eg915);
        assert_eq!(Module::from_model("EG800K"), Module::Other);
        assert_eq!(Module::from_model(""), Module::Other);
    }

    #[test]
    fn probe_rates_last_first_and_unique() {
        assert_eq!(
            probe_rates(Some(3_000_000)).as_slice(),
            &[3_000_000, DEFAULT_BAUDRATE, 921_600]
        );
        assert_eq!(
            probe_rates(None).as_slice(),
            &[DEFAULT_BAUDRATE, 921_600, 3_000_000]
        );
    }

    #[test]
    fn best_baudrate_within_max_and_skips_failed() {
        let any_host = MAX_BAUDRATE;
        assert_eq!(Module::Ec21.best_baudrate(any_host, &[]), 3_000_000);
        assert_eq!(Module::Ec21.best_baudrate(any_host, &[3_000_000]), 921_600);
        assert_eq!(
            Module::Ec21.best_baudrate(any_host, &[3_000_000, 921_600]),
            DEFAULT_BAUDRATE
        );
        assert_eq!(Module::Eg915n.best_baudrate(any_host, &[]), 921_600);
        assert_eq!(Module::Eg915.best_baudrate(any_host, &[]), DEFAULT_BAUDRATE);
        assert_eq!(Module::Other.best_baudrate(any_host, &[]), DEFAULT_BAUDRATE);
        assert_eq!(
            Module::Eg915n.best_baudrate(DEFAULT_BAUDRATE, &[]),
            DEFAULT_BAUDRATE
        );
    }
}
