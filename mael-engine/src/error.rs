use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaelTypeError {
    InvalidTriggerStatus,
    MissingCountCompare,
    UnexpectedCountCompare,
}

impl fmt::Display for MaelTypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTriggerStatus => {
                write!(f, "trigger status must be proposed in Mael V1")
            }
            Self::MissingCountCompare => {
                write!(f, "count requirements must include a compare clause")
            }
            Self::UnexpectedCountCompare => {
                write!(
                    f,
                    "non-count requirements must not include a compare clause"
                )
            }
        }
    }
}

impl std::error::Error for MaelTypeError {}
