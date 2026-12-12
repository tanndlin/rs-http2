use std::fmt;
use std::str::FromStr;

pub enum PsuedoHeader {
    Method,
    Scheme,
    Authority,
    Path,
    Status,
}

impl FromStr for PsuedoHeader {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            ":method" => Self::Method,
            ":scheme" => Self::Scheme,
            ":authority" => Self::Authority,
            ":path" => Self::Path,
            ":status" => Self::Status,
            _ => return Err(()),
        })
    }
}

impl fmt::Display for PsuedoHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Method => ":method",
            Self::Scheme => ":scheme",
            Self::Authority => ":authority",
            Self::Path => ":path",
            Self::Status => ":status",
        })
    }
}
