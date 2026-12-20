//! SD memory cards: the protocol is sd-storage's `sd-card` crate, shared
//! with the other boards' HALs; this chip's controller is
//! [`crate::sdmmc::Host`], its [`Bus`].

pub use sd_card::*;
