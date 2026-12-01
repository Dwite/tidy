//! Proptest settings from the environment, one rule for every property test that uses them.

use proptest::test_runner::{Config, FileFailurePersistence, RngSeed};

/// The number in the environment variable `name`, else `default`. A value that is not a number
/// panics: a mistyped seed must not run the fixed cases while it claims to explore others.
pub fn env_number(name: &str, default: u64) -> u64 {
    parse_env_number(name, std::env::var(name).ok().as_deref(), default)
}

/// [`env_number`] on a given value, for the tests of the rule itself.
pub fn parse_env_number(name: &str, value: Option<&str>, default: u64) -> u64 {
    value.map_or(default, |v| {
        v.parse()
            .unwrap_or_else(|_| panic!("{name}={v:?} is not a number"))
    })
}

/// `PROPTEST_CASES` cases (else `cases`) from the fixed seed `PROPTEST_RNG_SEED` (else `seed`),
/// with failures kept in `proptest-regressions`. The default `ChaCha` RNG with a fixed seed:
/// Windows and macOS explore the same cases.
pub fn fixed_config(cases: u32, seed: u64) -> Config {
    Config {
        cases: env_number("PROPTEST_CASES", u64::from(cases))
            .try_into()
            .expect("PROPTEST_CASES fits a u32"),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        rng_seed: RngSeed::Fixed(env_number("PROPTEST_RNG_SEED", seed)),
        ..Config::default()
    }
}
