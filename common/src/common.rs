use std::{
    fmt,
    hash::{Hash, Hasher},
    time::Duration,
};

use serde::{de::Visitor, Deserialize, Deserializer, Serializer};

use crate::{action::CustomAction, parameters::ScenarioParameters, variables::ScenarioVariables};

pub fn hash_params_and_actions(
    params: &ScenarioParameters,
    actions: &[CustomAction],
    variables: &ScenarioVariables,
) -> u64 {
    let mut state = std::collections::hash_map::DefaultHasher::new();
    params.hash(&mut state);
    variables.hash(&mut state);
    for action in actions {
        action.hash(&mut state);
    }
    state.finish()
}

pub fn deserialize_null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    let opt = Option::deserialize(d)?;
    Ok(opt.unwrap_or_default())
}

/// An optional duration written as text (`30s`, `10m`); absent or null is `None`.
pub fn deserialize_opt_duration<'de, D>(d: D) -> Result<Option<Duration>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(text) = Option::<String>::deserialize(d)? else {
        return Ok(None);
    };
    Duration::try_from(&crate::parameters::TestParameter::Text(text.clone()))
        .map(Some)
        .map_err(|_| serde::de::Error::custom(format!("invalid duration `{text}`")))
}

pub fn serialize_opt_duration<S>(v: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match v {
        None => serializer.serialize_none(),
        Some(d) => serializer.serialize_some(&format!("{}ms", d.as_millis())),
    }
}

pub fn default_timeout() -> Duration {
    Duration::from_secs(30)
}

pub fn deserialize_duration<'de, D>(d: D) -> Result<Duration, D::Error>
where
    D: Deserializer<'de>,
{
    d.deserialize_str(StrDurationVisitor)
}

pub fn serialize_duration<S>(v: &Duration, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let millis = v.as_millis();
    if millis % 1000 == 0 {
        serializer.serialize_str(&format!("{}s", v.as_secs()))
    } else {
        serializer.serialize_str(&format!("{}ms", millis))
    }
}

struct StrDurationVisitor;

impl<'de> Visitor<'de> for StrDurationVisitor {
    type Value = Duration;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a valid string duration")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        // YAML hands a blank value (`timeout:`) over as an empty string.
        if v.trim().is_empty() {
            return Ok(default_timeout());
        }
        string_to_duration(v).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "{v:?} is not a valid duration; use a whole number with s, m, h or ms (30s, 5m)"
            ))
        })
    }

    /// A blank value (`timeout:`) leaves the duration unset.
    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Ok(default_timeout())
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Ok(default_timeout())
    }
}

/// Parses `30`, `30s`, `5m`, `1h` or `500ms`. `None` for anything else, including a
/// number that does not fit: a duration is never guessed.
pub fn string_to_duration(v: &str) -> Option<Duration> {
    let v = v.trim();
    if let Some(millis) = v.strip_suffix("ms") {
        return millis.trim().parse::<u64>().ok().map(Duration::from_millis);
    }
    // Each unit letter is one byte, so slicing it off cannot split a character.
    let (digits, seconds_per_unit) = match v.chars().last()? {
        's' => (&v[..v.len() - 1], 1),
        'm' => (&v[..v.len() - 1], 60),
        'h' => (&v[..v.len() - 1], 3600),
        last if last.is_ascii_digit() => (v, 1),
        _ => return None,
    };
    let count = digits.trim().parse::<u64>().ok()?;
    count.checked_mul(seconds_per_unit).map(Duration::from_secs)
}

#[test]
fn should_parse_duration() {
    assert_eq!(Duration::from_secs(30), string_to_duration("30s").unwrap());
    assert_eq!(Duration::from_secs(30), string_to_duration("30").unwrap());
    assert_eq!(Duration::from_secs(60), string_to_duration("1m").unwrap());
    assert_eq!(Duration::from_secs(3600), string_to_duration("1h").unwrap());
    // milliseconds suffix
    assert_eq!(
        Duration::from_millis(500),
        string_to_duration("500ms").unwrap()
    );
    assert_eq!(
        Duration::from_millis(1000),
        string_to_duration("1000ms").unwrap()
    );
    // single-digit numeric char
    assert_eq!(Duration::from_secs(5), string_to_duration("5").unwrap());
    // an unknown suffix is refused, not read as seconds
    assert!(string_to_duration("3x").is_none());
    // empty string returns None
    assert!(string_to_duration("").is_none());
}

#[test]
fn should_reject_durations_it_cannot_read_instead_of_guessing() {
    for bad in [
        "5é",
        "abc",
        "1d",
        "x",
        "ms",
        "-5s",
        "99999999999999999999s",
        "18446744073709551615h",
    ] {
        assert_eq!(string_to_duration(bad), None, "{bad:?}");
    }
}

#[test]
fn should_report_a_bad_phase_timeout_instead_of_using_30s() {
    let scene = serde_yaml::from_str::<crate::scenario::TestScene>(
        "name: s\nphases: []\nphase_timeout: 5é\n",
    );
    assert!(scene.is_err());
}

#[test]
fn should_use_the_default_when_a_duration_is_left_blank() {
    let scene =
        serde_yaml::from_str::<crate::scenario::TestScene>("name: s\nphases: []\nphase_timeout:\n")
            .unwrap();
    assert_eq!(scene.phase_timeout, default_timeout());
}
