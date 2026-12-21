//! The shader effects that come with Beacon. Each is a GLSL file in the
//! format Ghostty and Shadertoy use, kept in the program itself; the
//! settings name one as `builtin:<id>`.

use beacon_render::Motion;

pub struct Effect {
    /// The name in the config file, after `builtin:`.
    pub id: &'static str,
    /// The name shown to the user.
    pub name: &'static str,
    pub about: &'static str,
    pub source: &'static str,
}

impl Effect {
    /// When its picture changes by itself. The effects that follow the
    /// cursor's moves are over after the time their files give them.
    pub fn motion(&self) -> Motion {
        match self.id {
            "cursor-trail" => Motion::AfterCursor(0.35),
            "cursor-ripple" => Motion::AfterCursor(0.6),
            _ => Motion::of(self.source),
        }
    }
}

/// What a `shader-file` setting starts with to name one of these.
pub const PREFIX: &str = "builtin:";

pub const EFFECTS: &[Effect] = &[
    Effect { id: "glow", name: "Glow", about: "A soft light around the text", source: include_str!("../shaders/glow.glsl") },
    Effect { id: "scanlines", name: "Scanlines", about: "Faint lines across the screen, nothing else", source: include_str!("../shaders/scanlines.glsl") },
    Effect { id: "amber", name: "Amber monitor", about: "Everything in the amber of an old monitor", source: include_str!("../shaders/amber.glsl") },
    Effect { id: "green", name: "Green monitor", about: "Everything in the green of an old monitor", source: include_str!("../shaders/green.glsl") },
    Effect { id: "night", name: "Night light", about: "Warmer colours, easier on the eyes late at night", source: include_str!("../shaders/night.glsl") },
    Effect { id: "greyscale", name: "Greyscale", about: "No colour, only light and dark", source: include_str!("../shaders/greyscale.glsl") },
    Effect { id: "vignette", name: "Vignette", about: "The corners fade, the middle stays clear", source: include_str!("../shaders/vignette.glsl") },
    Effect { id: "grain", name: "Film grain", about: "A fine moving grain, like film", source: include_str!("../shaders/grain.glsl") },
    Effect { id: "reading-line", name: "Reading line", about: "The line the cursor is on is lit, to keep your place", source: include_str!("../shaders/reading-line.glsl") },
    Effect { id: "cursor-trail", name: "Cursor trail", about: "The cursor leaves a fading streak where it jumps from", source: include_str!("../shaders/cursor-trail.glsl") },
    Effect { id: "cursor-glow", name: "Cursor glow", about: "A halo around the cursor, so it is never lost", source: include_str!("../shaders/cursor-glow.glsl") },
    Effect { id: "cursor-ripple", name: "Cursor ripple", about: "A ring spreads from the cursor each time it moves", source: include_str!("../shaders/cursor-ripple.glsl") },
    Effect { id: "matrix", name: "Digital rain", about: "Green streaks fall behind the text", source: include_str!("../shaders/matrix.glsl") },
    Effect { id: "starfield", name: "Starfield", about: "Stars drift past behind the text", source: include_str!("../shaders/starfield.glsl") },
    Effect { id: "aurora", name: "Aurora", about: "Slow bands of green and violet light behind the text", source: include_str!("../shaders/aurora.glsl") },
    Effect { id: "plasma", name: "Plasma", about: "Slow rolling colours behind the text", source: include_str!("../shaders/plasma.glsl") },
    Effect { id: "underwater", name: "Underwater", about: "The screen sways as if seen through water", source: include_str!("../shaders/underwater.glsl") },
    Effect { id: "heat-haze", name: "Heat haze", about: "The air shimmers, rising from the bottom", source: include_str!("../shaders/heat-haze.glsl") },
    Effect { id: "glitch", name: "Glitch", about: "Now and then the picture tears and its colours split", source: include_str!("../shaders/glitch.glsl") },
    Effect { id: "vhs", name: "VHS tape", about: "Colour bleed, a rolling band of noise, a tired picture", source: include_str!("../shaders/vhs.glsl") },
    Effect { id: "hologram", name: "Hologram", about: "A blue, flickering projection", source: include_str!("../shaders/hologram.glsl") },
    Effect { id: "snow", name: "Snowfall", about: "Snow falls behind the text", source: include_str!("../shaders/snow.glsl") },
    Effect { id: "embers", name: "Embers", about: "Sparks rise from the bottom of the pane", source: include_str!("../shaders/embers.glsl") },
    Effect { id: "fireflies", name: "Fireflies", about: "A few lights wander behind the text", source: include_str!("../shaders/fireflies.glsl") },
    Effect { id: "rainbow", name: "Rainbow text", about: "The text takes the colours of a slowly moving rainbow", source: include_str!("../shaders/rainbow.glsl") },
    Effect { id: "synthwave", name: "Synthwave", about: "A glowing grid runs to the horizon behind the text", source: include_str!("../shaders/synthwave.glsl") },
    Effect { id: "rain", name: "Rain", about: "Rain streaks down behind the text", source: include_str!("../shaders/rain.glsl") },
    Effect { id: "spotlight", name: "Spotlight", about: "The pane dims away from the cursor", source: include_str!("../shaders/spotlight.glsl") },
    Effect { id: "pixels", name: "Old LCD", about: "The dots of an early flat screen", source: include_str!("../shaders/pixels.glsl") },
    Effect { id: "breathe", name: "Breathing", about: "The whole pane slowly brightens and dims, a reminder to breathe", source: include_str!("../shaders/breathe.glsl") },
];

/// The effect a `shader-file` setting names, if it names a built-in one:
/// `Some(None)` when it does and there is none by that name.
pub fn named(file: &std::path::Path) -> Option<Option<&'static Effect>> {
    let id = file.to_str()?.strip_prefix(PREFIX)?;
    Some(EFFECTS.iter().find(|e| e.id == id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_effect_compiles() {
        for effect in EFFECTS {
            if let Err(e) = beacon_render::check_custom_shader(effect.source) {
                panic!("{}: {e}", effect.id);
            }
        }
    }

    #[test]
    fn effects_that_stand_still_are_not_drawn_over_and_over() {
        let still: Vec<&str> = EFFECTS.iter().filter(|e| e.motion() == Motion::Still).map(|e| e.id).collect();
        assert_eq!(still, ["glow", "scanlines", "amber", "green", "night", "greyscale", "vignette", "reading-line", "spotlight", "pixels"]);
        // The time each cursor effect is given is the one in its file.
        for (id, seconds) in [("cursor-trail", "since / 0.35"), ("cursor-ripple", "since / 0.6")] {
            let effect = EFFECTS.iter().find(|e| e.id == id).unwrap();
            assert!(effect.source.contains(seconds), "{id}");
            assert!(matches!(effect.motion(), Motion::AfterCursor(_)), "{id}");
        }
    }

    #[test]
    fn effects_are_found_by_the_name_in_the_settings() {
        assert_eq!(named("builtin:glow".as_ref()).flatten().map(|e| e.name), Some("Glow"));
        assert!(named("builtin:no-such".as_ref()).is_some_and(|e| e.is_none()));
        assert!(named("shaders/glow.glsl".as_ref()).is_none());
        let mut ids: Vec<&str> = EFFECTS.iter().map(|e| e.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), EFFECTS.len(), "no two share a name");
    }
}
