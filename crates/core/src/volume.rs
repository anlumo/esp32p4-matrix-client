//! From the sliders in the menu to the registers of the two audio chips.

/// The ES8311's volume register for the loudspeaker: half a decibel per step,
/// 0xBF is 0 dB. More would only distort, so 100 % ends there.
pub fn speaker_register(percent: u32) -> u8 {
    const FULL: u32 = 0xBF;
    // As in Espressif's driver: 1 % is 49.5 dB below full.
    const RANGE: u32 = 99;
    match percent.min(100) {
        0 => 0,
        percent => (FULL - RANGE + (percent - 1) * RANGE / 99) as u8,
    }
}

/// The ES7210's gain for the microphones: 0 to 30 dB in steps of 3 dB, then 33,
/// 34.5, 36 and 37.5 dB. `None` is off.
pub fn microphone_gain(percent: u32) -> Option<u8> {
    const HIGHEST: u32 = 14;
    match percent.min(100) {
        0 => None,
        percent => Some((percent * HIGHEST / 100) as u8),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speaker_goes_from_silent_to_full_without_a_step_back() {
        assert_eq!(speaker_register(0), 0);
        assert_eq!(speaker_register(1), 0xBF - 99);
        assert_eq!(speaker_register(100), 0xBF);
        assert_eq!(speaker_register(1000), 0xBF);
        let all: Vec<u8> = (0..=100).map(speaker_register).collect();
        assert!(all.is_sorted_by(|a, b| a < b), "{all:?}");
    }

    #[test]
    fn the_microphone_uses_every_gain_and_can_be_off() {
        assert_eq!(microphone_gain(0), None);
        assert_eq!(microphone_gain(1), Some(0));
        assert_eq!(microphone_gain(100), Some(14));
        assert_eq!(microphone_gain(1000), Some(14));
        let mut all: Vec<u8> = (1..=100).filter_map(microphone_gain).collect();
        assert!(all.is_sorted());
        all.dedup();
        assert_eq!(all, (0..=14).collect::<Vec<u8>>());
    }
}
