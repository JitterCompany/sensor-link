//! What the server received in one run.

use core::{fmt, str::FromStr};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// Payload bytes that arrived
    pub bytes: u64,
    /// Blocks or messages with wrong content, or missing before the next one
    pub bad: u32,
    /// From the first payload byte to the last
    pub micros: u64,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.bytes, self.bad, self.micros)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct NotASummary;

impl FromStr for Summary {
    type Err = NotASummary;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        fn next<T: FromStr>(words: &mut core::str::SplitWhitespace) -> Result<T, NotASummary> {
            words
                .next()
                .and_then(|word| word.parse().ok())
                .ok_or(NotASummary)
        }
        let mut words = text.split_whitespace();
        Ok(Self {
            bytes: next(&mut words)?,
            bad: next(&mut words)?,
            micros: next(&mut words)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_the_wire() {
        let summary = Summary {
            bytes: 1 << 40,
            bad: 2,
            micros: 30_000_000,
        };
        assert_eq!(summary.to_string().parse(), Ok(summary));
        assert_eq!("1 2".parse::<Summary>(), Err(NotASummary));
    }
}
