pub mod clientcount;
pub mod clientlist;
pub mod clientproximity;
pub mod getclientdetail;
pub mod getclientenrichment;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ClientType {
    Wired,
    Wireless,
}

impl ClientType {
    pub fn api_value(self) -> &'static str {
        match self {
            Self::Wired => "Wired",
            Self::Wireless => "Wireless",
        }
    }
}
