/// The corpus's supported geography: a small, deliberate zone set.
/// The dense local cast defaults to America/Montreal; the other five
/// are the deliberate outliers assigned to genuinely foreign
/// correspondents. Worlds authored before geography carry no zone
/// fields and resolve everywhere to the local default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum ZoneId {
    #[serde(rename = "America/Montreal")]
    Montreal,
    #[serde(rename = "America/Los_Angeles")]
    LosAngeles,
    #[serde(rename = "Europe/London")]
    London,
    #[serde(rename = "Europe/Paris")]
    Paris,
    #[serde(rename = "Asia/Kolkata")]
    Kolkata,
    #[serde(rename = "Africa/Johannesburg")]
    Johannesburg,
}

impl ZoneId {
    /// The zone a cast member with no authored zone lives in.
    pub fn resolve(option: Option<ZoneId>) -> ZoneId {
        option.unwrap_or(ZoneId::Montreal)
    }
}

/// Parse an IANA zone name; anything unrecognized (including the bare
/// sending domains legacy call sites pass through) is the local
/// default, so hand-authored worlds and pre-geography code paths land
/// somewhere coherent instead of failing.
impl From<&str> for ZoneId {
    fn from(name: &str) -> ZoneId {
        match name.trim() {
            "America/Los_Angeles" => ZoneId::LosAngeles,
            "Europe/London" => ZoneId::London,
            "Europe/Paris" => ZoneId::Paris,
            "Asia/Kolkata" => ZoneId::Kolkata,
            "Africa/Johannesburg" => ZoneId::Johannesburg,
            _ => ZoneId::Montreal,
        }
    }
}
