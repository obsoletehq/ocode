use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::OcodeError;

macro_rules! string_enum {
    ($name:ident, $label:literal, { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = OcodeError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($text => Ok(Self::$variant),)+
                    other => Err(OcodeError::Invalid(format!("unknown {} {other:?}", $label))),
                }
            }
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowMode {
    #[default]
    Direct,
    Pr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    Plan,
    Ask,
    #[default]
    Safe,
    Bypass,
}

string_enum!(PolicyMode, "permission mode", {
    Plan => "plan",
    Ask => "ask",
    Safe => "safe",
    Bypass => "bypass",
});

/// How much the model may think before answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Off,
    Low,
    #[default]
    Medium,
    High,
    Max,
}

string_enum!(Effort, "effort", {
    Off => "off",
    Low => "low",
    Medium => "medium",
    High => "high",
    Max => "max",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PonytailMode {
    Off,
    Lite,
    #[default]
    Full,
    Ultra,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    #[default]
    Propose,
    Auto,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_efforts_round_trip_as_strings() {
        for mode in PolicyMode::ALL {
            assert_eq!(mode.to_string().parse::<PolicyMode>().unwrap(), *mode);
        }
        for effort in Effort::ALL {
            assert_eq!(effort.to_string().parse::<Effort>().unwrap(), *effort);
        }
        assert!("yolo".parse::<PolicyMode>().is_err());
        assert_eq!(Effort::default(), Effort::Medium);
    }
}
