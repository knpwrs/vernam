//! The reaction bar's emoji, as Desktop picks them, for every app that
//! shows one: the account's preferred six, else Signal's defaults in the
//! chosen skin tone.

use crate::{SkinTone, by_glyph};

/// Signal's reaction set (Desktop's `DEFAULT_PREFERRED_REACTION_EMOJI`).
pub const DEFAULT_REACTIONS: [&str; 6] = ["❤️", "👍", "👎", "😂", "😮", "😢"];

/// Settings key: the skin tone picked in the emoji picker, as an index into
/// [`SkinTone::ALL`] (`"none"` for none).
pub const SKIN_TONE_SETTING: &str = "emoji.skin_tone";

/// The skin tone a [`SKIN_TONE_SETTING`] value names.
pub fn tone_from_setting(value: Option<&str>) -> Option<SkinTone> {
    let ix: usize = value?.parse().ok()?;
    SkinTone::ALL.get(ix).copied()
}

/// The defaults in the chosen skin tone (`getDefaultPreferredReactionEmojis`).
pub fn default_reactions(tone: Option<SkinTone>) -> Vec<String> {
    DEFAULT_REACTIONS.iter().map(|base| by_glyph(base).map_or(*base, |(e, _)| e.glyph_with(tone)).to_owned()).collect()
}

/// The reaction bar's six (Desktop's `getPreferredReactionEmoji`): each
/// stored one that's an emoji, as stored, else the default in the skin
/// tone.
pub fn preferred_reactions(stored: &[String], tone: Option<SkinTone>) -> Vec<String> {
    default_reactions(tone)
        .into_iter()
        .enumerate()
        .map(|(ix, default)| stored.get(ix).filter(|e| by_glyph(e).is_some()).cloned().unwrap_or(default))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_reactions_fill_in_desktops_defaults() {
        let defaults = default_reactions(None);
        assert_eq!(preferred_reactions(&[], None), defaults);
        let stored = ["🔥".to_owned(), "not an emoji".to_owned()];
        let shown = preferred_reactions(&stored, None);
        assert_eq!(shown[..3], ["🔥".to_owned(), defaults[1].clone(), defaults[2].clone()]);
        // The defaults take the skin tone; stored ones stay as they are.
        let dark = preferred_reactions(&stored, Some(SkinTone::ALL[4]));
        assert_eq!(dark[0], "🔥");
        assert_ne!(dark[1], defaults[1]);
    }

    #[test]
    fn skin_tones_by_their_setting() {
        assert_eq!(tone_from_setting(Some("4")), Some(SkinTone::Dark));
        assert_eq!(tone_from_setting(Some("none")), None);
        assert_eq!(tone_from_setting(None), None);
    }
}
