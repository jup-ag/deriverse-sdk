// Primitives-only crate for the Deriverse integration.
//
// The Jupiter `Amm` adapter is intentionally NOT part of this crate. It is
// maintained in jupiter-core-rs (jupiter-core/src/amms/deriverse_amm.rs), so
// this crate carries no `jupiter-amm-interface` dependency that could conflict
// with the core-rs workspace versions.
//
// Only the program-faithful primitives shared with the core-rs integration
// live here: instrument/orderbook decode, the AMM curve and the quote math.
// Moved from jup-ag/jupiter-deriverse@jupiter-solana-4 (5c532b6), now archived.

pub mod amm;
pub mod helper;
pub mod instrument;
pub mod lines_linked_list;
pub mod order_book;
pub mod orders_linked_list;
pub mod quote;

// Re-export so consumers (jupiter-core-rs) reach the program-faithful state /
// math types through this crate without depending on drv-models directly.
pub use drv_models;

/// Local error type replacing the SDK's former `jupiter_amm_interface::AmmError`
/// dependency. The primitives only ever construct `Custom(String)`.
#[derive(Debug, Clone, PartialEq)]
pub enum DeriverseError {
    Custom(String),
}

impl From<&str> for DeriverseError {
    fn from(value: &str) -> Self {
        DeriverseError::Custom(value.to_string())
    }
}

impl From<String> for DeriverseError {
    fn from(value: String) -> Self {
        DeriverseError::Custom(value)
    }
}

pub type Result<T> = std::result::Result<T, DeriverseError>;

#[cfg(any(not(test), feature = "mainnet-test"))]
pub mod program_id {

    use drv_models::new_types::version::Version;
    use solana_pubkey::declare_id;

    declare_id!("DRVSpZ2YUYYKgZP8XtLhAGtT1zYSCKzeHfb4DgRnrgqD");
    pub const VERSION: Version = Version(1);
}

#[cfg(all(test, not(feature = "mainnet-test")))]
pub mod program_id {
    use drv_models::new_types::version::Version;
    use solana_pubkey::declare_id;

    declare_id!("hSuxfshizdWKiWCVBPhrLBq1yuwLPrGnfmii3JUn613");
    pub const VERSION: Version = Version(1);
}
