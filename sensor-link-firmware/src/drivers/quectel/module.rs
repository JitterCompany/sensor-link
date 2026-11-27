//! Which Quectel module is fitted, and what the driver needs to know about it.
//!
//! See ADR-0002 (`docs/decisions/architecture/0002-quectel-module-detection.md`).

use heapless::Vec;

use super::DEFAULT_BAUDRATE;

/// A Quectel module, identified from the model line of `ATI`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Module {
    Ec21,
    Ec25,
    Eg915n,
    /// A model the driver does not know. It runs with [`Module::Other`]'s fallback parameters.
    Other,
}

/// What the driver does differently per module. Facts of the module, not of the host.
pub(crate) struct ModuleParams {
    /// `Some(rate)`: switch to this rate with `AT+IPR`. `None`: stay at the boot rate.
    pub target_baudrate: Option<u32>,
    /// Store the target rate with `AT&W`, so the module boots at it.
    pub persist_baudrate: bool,
}

impl Module {
    /// Every module the driver supports
    pub const SUPPORTED: &'static [Module] = &[Module::Ec21, Module::Ec25, Module::Eg915n];

    /// Every supported module, and an unknown one with fallback parameters: a host
    /// that takes any card, so a new card can still come online and get the
    /// update that adds its module.
    pub const ANY: &'static [Module] = &[Module::Ec21, Module::Ec25, Module::Eg915n, Module::Other];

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
        } else {
            Module::Other
        }
    }

    pub(crate) const fn params(self) -> ModuleParams {
        match self {
            Module::Ec21 | Module::Ec25 => ModuleParams {
                target_baudrate: Some(3_000_000),
                persist_baudrate: true,
            },
            // 1 Mbaud failed on a test host. 921600 and a stored rate are measured in #69.
            Module::Eg915n => ModuleParams {
                target_baudrate: None,
                persist_baudrate: false,
            },
            Module::Other => ModuleParams {
                target_baudrate: None,
                persist_baudrate: false,
            },
        }
    }
}

/// Baud rates to probe, in order: the last one that worked, the boot rate, then
/// every rate an accepted module may have stored.
pub(crate) fn probe_rates(last: Option<u32>, accepted: &[Module]) -> Vec<u32, 4> {
    let mut rates = Vec::new();
    let stored = accepted
        .iter()
        .filter(|module| module.params().persist_baudrate)
        .filter_map(|module| module.params().target_baudrate);
    for rate in last.into_iter().chain([DEFAULT_BAUDRATE]).chain(stored) {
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
        assert_eq!(Module::from_model("EG800K"), Module::Other);
        assert_eq!(Module::from_model(""), Module::Other);
    }

    #[test]
    fn probe_rates_last_first_and_unique() {
        assert_eq!(
            probe_rates(Some(3_000_000), Module::ANY).as_slice(),
            &[3_000_000, DEFAULT_BAUDRATE]
        );
        assert_eq!(
            probe_rates(None, Module::ANY).as_slice(),
            &[DEFAULT_BAUDRATE, 3_000_000]
        );
        assert_eq!(
            probe_rates(None, &[Module::Eg915n]).as_slice(),
            &[DEFAULT_BAUDRATE]
        );
    }
}
