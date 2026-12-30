//! What Windows' region settings say about units and clocks, for the weather
//! (plan §17): Settings > Time & language > Language & region.

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::core::{PCWSTR, w};

use crate::win::{from_wide_nul, read_value};

#[derive(Clone, Copy)]
pub struct Region {
    /// The U.S. measurement system: °F and mph.
    pub us_units: bool,
    /// "3 PM" rather than "15:00".
    pub twelve_hour: bool,
}

impl Region {
    /// Read the current values; the user can change them at any time. A
    /// value that is missing reads as metric and 24-hour.
    pub fn read() -> Self {
        Self {
            us_units: international(w!("iMeasure")).as_deref() == Some("1"),
            twelve_hour: international(w!("iTime")).as_deref() == Some("0"),
        }
    }
}

fn international(value: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 8];
    let mut bytes = size_of_val(&buffer) as u32;
    read_value(
        HKEY_CURRENT_USER,
        w!("Control Panel\\International"),
        value,
        RRF_RT_REG_SZ,
        buffer.as_mut_ptr().cast(),
        &mut bytes,
    )?;
    Some(from_wide_nul(&buffer))
}
