//! User-selectable TV text readability boost (size and weight), applied in the shared view
//! text helper. Defaults reproduce the custom fork's previous 1080p boost.
use serde::{Deserialize, Deserializer, Serialize};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TextSize {
    Standard,
    #[default]
    Large,
    Larger,
    Huge,
}

impl TextSize {
    pub const ALL: [Self; 4] = [Self::Standard, Self::Large, Self::Larger, Self::Huge];

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|option| *option == self)
            .unwrap_or(1)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Standard => "textSizeStandard",
            Self::Large => "textSizeLarge",
            Self::Larger => "textSizeLarger",
            Self::Huge => "textSizeHuge",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TextWeight {
    Standard,
    #[default]
    Bold,
    Bolder,
}

impl TextWeight {
    pub const ALL: [Self; 3] = [Self::Standard, Self::Bold, Self::Bolder];

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|option| *option == self)
            .unwrap_or(1)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Standard => "textWeightStandard",
            Self::Bold => "textWeightBold",
            Self::Bolder => "textWeightBolder",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FontFamily {
    #[default]
    Noto,
    Sarasa,
    Harmony,
    MiSans,
    PuHuiTi,
    Lxgw,
}

impl FontFamily {
    pub const ALL: [Self; 6] = [
        Self::Noto,
        Self::Sarasa,
        Self::Harmony,
        Self::MiSans,
        Self::PuHuiTi,
        Self::Lxgw,
    ];

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|option| *option == self)
            .unwrap_or(0)
    }

    pub fn file_key(self) -> &'static str {
        match self {
            Self::Noto => "noto",
            Self::Sarasa => "sarasa",
            Self::Harmony => "harmony",
            Self::MiSans => "misans",
            Self::PuHuiTi => "puhui",
            Self::Lxgw => "lxgw",
        }
    }

    pub fn from_slot(slot: u16) -> Option<Self> {
        match slot {
            1 => Some(Self::Sarasa),
            2 => Some(Self::Harmony),
            3 => Some(Self::MiSans),
            4 => Some(Self::PuHuiTi),
            5 => Some(Self::Lxgw),
            _ => None,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Noto => "fontNoto",
            Self::Sarasa => "fontSarasa",
            Self::Harmony => "fontHarmony",
            Self::MiSans => "fontMiSans",
            Self::PuHuiTi => "fontPuHuiTi",
            Self::Lxgw => "fontLxgw",
        }
    }
}

pub fn deserialize_family<'de, D: Deserializer<'de>>(deserializer: D) -> Result<FontFamily, D::Error> {
    Ok(
        match serde_json::Value::deserialize(deserializer)?.as_str() {
            Some("sarasa") => FontFamily::Sarasa,
            Some("harmony") => FontFamily::Harmony,
            Some("misans") => FontFamily::MiSans,
            Some("puhuiti") => FontFamily::PuHuiTi,
            Some("lxgw") => FontFamily::Lxgw,
            _ => FontFamily::Noto,
        },
    )
}

pub fn deserialize_size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<TextSize, D::Error> {
    Ok(
        match serde_json::Value::deserialize(deserializer)?.as_str() {
            Some("standard") => TextSize::Standard,
            Some("larger") => TextSize::Larger,
            Some("huge") => TextSize::Huge,
            _ => TextSize::Large,
        },
    )
}

pub fn deserialize_weight<'de, D: Deserializer<'de>>(deserializer: D) -> Result<TextWeight, D::Error> {
    Ok(
        match serde_json::Value::deserialize(deserializer)?.as_str() {
            Some("standard") => TextWeight::Standard,
            Some("bolder") => TextWeight::Bolder,
            _ => TextWeight::Bold,
        },
    )
}

thread_local! {
    static ACTIVE: Cell<(TextSize, TextWeight, FontFamily)> =
        const { Cell::new((TextSize::Large, TextWeight::Bold, FontFamily::Noto)) };
}

pub fn set_active(size: TextSize, weight: TextWeight, family: FontFamily) {
    ACTIVE.with(|active| active.set((size, weight, family)));
}

pub fn active_family() -> FontFamily {
    ACTIVE.with(|active| active.get().2)
}

pub fn boost_size(size: f32) -> f32 {
    let (level, _, _) = ACTIVE.with(|active| active.get());
    let delta = match level {
        TextSize::Standard => 0.,
        TextSize::Large => match size {
            s if s <= 15.5 => 2.2,
            s if s <= 20.5 => 1.8,
            s if s <= 26.5 => 1.2,
            _ => 0.,
        },
        TextSize::Larger => match size {
            s if s <= 15.5 => 3.6,
            s if s <= 20.5 => 3.0,
            s if s <= 26.5 => 2.0,
            _ => 0.,
        },
        TextSize::Huge => match size {
            s if s <= 15.5 => 5.0,
            s if s <= 20.5 => 4.2,
            s if s <= 26.5 => 3.0,
            _ => 0.,
        },
    };
    size + delta
}

pub fn boost_weight(weight: u16) -> u16 {
    let (_, level, _) = ACTIVE.with(|active| active.get());
    match level {
        TextWeight::Standard => weight,
        TextWeight::Bold => match weight {
            0..=399 => 450,
            400..=449 => 500,
            450..=499 => 550,
            500..=549 => 600,
            550..=599 => 600,
            600..=649 => 650,
            _ => 800,
        },
        TextWeight::Bolder => match weight {
            0..=399 => 500,
            400..=449 => 600,
            450..=499 => 600,
            500..=549 => 650,
            550..=599 => 650,
            600..=649 => 800,
            _ => 800,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_previous_boost() {
        set_active(TextSize::default(), TextWeight::default(), FontFamily::default());
        assert_eq!(TextSize::default(), TextSize::Large);
        assert_eq!(TextWeight::default(), TextWeight::Bold);
        assert!((boost_size(14.4) - 16.6).abs() < 0.001);
        assert!((boost_size(18.4) - 20.2).abs() < 0.001);
        assert!((boost_size(24.) - 25.2).abs() < 0.001);
        assert_eq!(boost_size(90.4), 90.4);
        assert_eq!(boost_weight(400), 500);
        assert_eq!(boost_weight(600), 650);
    }

    #[test]
    fn standard_and_bolder_levels_change_both_axes() {
        set_active(TextSize::Standard, TextWeight::Standard, FontFamily::Noto);
        assert_eq!(boost_size(18.4), 18.4);
        assert_eq!(boost_weight(400), 400);
        set_active(TextSize::Huge, TextWeight::Bolder, FontFamily::Sarasa);
        assert!(boost_size(14.4) > 19.);
        assert_eq!(boost_weight(400), 600);
        assert_eq!(boost_weight(600), 800);
        assert_eq!(active_family(), FontFamily::Sarasa);
        set_active(TextSize::Large, TextWeight::Bold, FontFamily::Noto);
    }

    #[test]
    fn saved_values_deserialize_or_fall_back_to_defaults() {
        let size: TextSize = serde_json::from_str::<TextSize>("k").unwrap_or_default();
        assert_eq!(size, TextSize::Large);
        assert_eq!(
            serde_json::from_str::<TextSize>("\"huge\"").unwrap_or_default(),
            TextSize::Huge
        );
        assert_eq!(
            serde_json::from_str::<TextWeight>("\"bolder\"").unwrap_or_default(),
            TextWeight::Bolder
        );
    }
}
