#![deny(unsafe_code)]

//! Traveler's Titles for Sunrise: a large title fades in and out over the HUD when the
//! player enters a new biome or dimension, or a region another mod named through [`api`].

pub mod api;
mod commands;
mod config;
mod titles;

use crate::config::{Kind, Lists, MOD_ID};
use crate::titles::{
    RegionTracker, Style, Title, backdrop_argb, backdrop_rect, description_id, opacity, origin,
    parse_color, subtitle_origin,
};
use mod_api::{
    ClientHost, ClientPlayerLoggingOutEvent, ClientTickPostEvent, ClientTickPreEvent, DrawContext,
    Hooks, Host, RegisterClientCommandsEvent, Registrar, RegistrationContext, RenderFramePreEvent,
    RenderGuiPostEvent, SoundPlay,
};
use std::sync::{Arc, Mutex};

/// Biomes whose titles show even when the player is underground
/// (`Biomes.LUSH_CAVES`, `Biomes.DRIPSTONE_CAVES` and the `travelerstitles:is_underground` tag).
const UNDERGROUND_BIOMES: [&str; 2] = ["minecraft:lush_caves", "minecraft:dripstone_caves"];
const UNDERGROUND_TAG: &str = "travelerstitles:is_underground";

/// Which kind of title an event or a pending title is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TitleKind {
    Biome,
    Dimension,
    /// A region another mod registered through [`api`].
    Region,
}

/// The subtitle's size as a share of the title's.
const SUBTITLE_SCALE: f32 = 0.6;

/// Posted on the client just before a biome, dimension or region title starts. Other mods listen to
/// it with `#[subscribe]` (their crate depends on this mod): they may change the text or
/// colour, or cancel the title; a cancelled title shows nothing and plays no sound.
#[derive(mod_api::Event)]
#[event(id = "travelerstitles:title_display", side = client, cancellable)]
#[non_exhaustive]
pub struct TitleDisplayEvent {
    /// Whether this is a biome, dimension or region title.
    pub kind: TitleKind,
    /// What the title is for: a biome or dimension id, or `source:region_id` for a region.
    pub id: String,
    /// The title text; a listener may replace it.
    pub text: String,
    /// The title colour as `0xRRGGBB`; a listener may replace it.
    pub color: u32,
    /// Set by a listener (or by returning `Flow::Cancel`) to drop the title.
    pub cancelled: bool,
}

impl TitleDisplayEvent {
    pub fn new(kind: TitleKind, id: String, text: String, color: u32) -> Self {
        Self {
            kind,
            id,
            text,
            color,
            cancelled: false,
        }
    }
}

/// A title that passed every rule and waits for its event to be posted.
struct Pending {
    kind: TitleKind,
    id: String,
    text: String,
    subtitle: String,
    color: u32,
    style: Style,
}

#[derive(Default)]
pub(crate) struct State {
    pub biome: Title,
    pub dimension: Title,
    pub region: Title,
    pub subtitle: String,
    pub regions: RegionTracker,
    pub lists: Lists,
    /// The dimension the player was in at the last tick, to notice a change.
    last_dimension: Option<String>,
    /// The frame's world partial tick, from `render_frame_pre`.
    partial_tick: f32,
}

impl State {
    fn show(&mut self, kind: TitleKind, text: String, subtitle: String, color: u32, style: &Style) {
        match kind {
            TitleKind::Dimension => self.dimension.display(text, color, style),
            TitleKind::Biome => self.biome.display(text, color, style),
            TitleKind::Region => {
                self.biome.clear_timer();
                self.region.display(text, color, style);
                self.subtitle = subtitle;
            }
        }
    }

    /// Ends a showing biome title while another mod hides them; true when they are hidden.
    fn hide_biome(&mut self, suppressed: bool) -> bool {
        if suppressed {
            self.biome.clear_timer();
        }
        suppressed
    }

    /// The title in the biome slot of the screen: a showing region title takes its place.
    fn place_title(&self) -> &Title {
        if self.region.is_showing() {
            &self.region
        } else {
            &self.biome
        }
    }
}

#[derive(Default)]
struct TravelersTitles {
    state: Arc<Mutex<State>>,
}

/// Run `f` on the shared state.
pub(crate) fn with_state<R>(state: &Mutex<State>, f: impl FnOnce(&mut State) -> R) -> R {
    f(&mut state.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A title's text and colour for `id`: the mod's own override first, then the vanilla-style
/// entry (`TravelersTitlesCommon` language lookups). None when no language has an entry.
pub(crate) fn biome_title(
    host: &dyn ClientHost,
    id: &str,
    default_color: u32,
) -> Option<(String, u32)> {
    let overridden = description_id("travelerstitles.biome", id)?;
    let normal = description_id("biome", id)?;
    let text = host
        .translate(&overridden)
        .or_else(|| host.translate(&normal))?;
    let color = host
        .translate(&format!("{overridden}.color"))
        .or_else(|| host.translate(&format!("{normal}.color")))
        .map_or(default_color, |c| parse_color(&c));
    Some((text, color))
}

/// A dimension's title: its entry, or `???` for a dimension nobody named.
pub(crate) fn dimension_title(
    host: &dyn ClientHost,
    id: &str,
    default_color: u32,
) -> (String, u32) {
    let Some(key) = description_id("travelerstitles", id) else {
        return ("???".to_owned(), default_color);
    };
    let text = host.translate(&key).unwrap_or_else(|| "???".to_owned());
    let color = host
        .translate(&format!("{key}.color"))
        .map_or(default_color, |c| parse_color(&c));
    (text, color)
}

pub(crate) fn play_entry_sound(host: &dyn ClientHost, kind: Kind) {
    let (volume, pitch) = config::sound(host, kind);
    let id = match kind {
        Kind::Biome => "travelerstitles:biome",
        Kind::Dimension => "travelerstitles:dimension",
    };
    let sound = SoundPlay::ui(id)
        .with_volume(volume.clamp(0.0, 2.0))
        .with_pitch(pitch.clamp(0.5, 2.0));
    let _ = host.play_local_sound(&sound, 0);
}

impl TravelersTitles {
    /// `TitleRenderManager.playerTick`: decide which titles start, post their events (outside
    /// the state lock, so a listener may do anything) and show the ones not cancelled.
    fn player_tick(&self, host: &mut dyn ClientHost) {
        for pending in self.collect(&*host) {
            let mut event =
                TitleDisplayEvent::new(pending.kind, pending.id, pending.text, pending.color);
            host.post(&mut event);
            // A listener may have hidden biome titles just now.
            if event.cancelled || (pending.kind == TitleKind::Biome && api::biomes_suppressed()) {
                continue;
            }
            with_state(&self.state, |state| {
                state.show(
                    pending.kind,
                    event.text,
                    pending.subtitle,
                    event.color,
                    &pending.style,
                );
            });
            let sound = match pending.kind {
                TitleKind::Dimension => Some(Kind::Dimension),
                // The biome sound would overlap the dimension's.
                TitleKind::Biome | TitleKind::Region => {
                    let dimension_showing = with_state(&self.state, |s| s.dimension.is_showing());
                    (!dimension_showing).then_some(Kind::Biome)
                }
            };
            if let Some(kind) = sound {
                play_entry_sound(&*host, kind);
            }
        }
    }

    /// The rules of `playerTick`: update the cooldowns and recent lists, and return the titles
    /// to show, the dimension's first.
    fn collect(&self, host: &dyn ClientHost) -> Vec<Pending> {
        let mut pending = Vec::new();
        let Some(player) = host.local_player() else {
            return pending;
        };
        let h: &dyn Host = host;
        let (Some(level), Some(pos), Some(dimension)) = (
            player.level(h),
            player.entity().block_position(h),
            player.dimension(h),
        ) else {
            return pending;
        };
        if !level.is_loaded(h, pos) {
            return pending;
        }
        let Some(dimension_type) = level.dimension_type(h) else {
            return pending;
        };
        let dimension = dimension.to_string();
        let underground = dimension_type.has_skylight && !level.can_see_sky(h, pos).unwrap_or(true);

        let biome_style = config::read_style(host, Kind::Biome);
        let dimension_style = config::read_style(host, Kind::Dimension);

        let regions_enabled = config::regions_enabled(host);
        let chunk = [pos[0].div_euclid(16), pos[2].div_euclid(16)];
        let hit = regions_enabled
            .then(|| api::at(&dimension, chunk))
            .flatten();
        let biomes_suppressed = api::biomes_suppressed();

        with_state(&self.state, |state| {
            // `playerChangedDimension`: forget the recent biomes when the dimension changes.
            let changed = state
                .last_dimension
                .as_ref()
                .is_some_and(|last| *last != dimension);
            state.last_dimension = Some(dimension.clone());
            if changed && biome_style.enabled && config::biome_reset_cache_on_dimension_change(host)
            {
                state.biome.clear_timer();
                state.biome.clear_recent();
                state.biome.displayed = None;
            }

            // Dimension title.
            let skip_dimension = underground && config::only_at_surface(host, Kind::Dimension);
            if !skip_dimension
                && dimension_style.enabled
                && !state.dimension.recently_shown(dimension_type.id)
                && !state.lists.dimensions.contains(&dimension)
            {
                let (text, color) = dimension_title(host, &dimension, dimension_style.color);
                state.dimension.add_recent(1, dimension_type.id.to_owned());
                pending.push(Pending {
                    kind: TitleKind::Dimension,
                    id: dimension.clone(),
                    text,
                    subtitle: String::new(),
                    color,
                    style: dimension_style,
                });
            }

            // Region title.
            if !regions_enabled {
                state.regions.clear();
                state.region.clear_timer();
            }
            let now = hit.as_ref().map(|h| (h.source.as_str(), h.id.as_str()));
            if state.regions.tick(now)
                && let Some(hit) = hit
            {
                pending.push(Pending {
                    kind: TitleKind::Region,
                    id: format!("{}:{}", hit.source, hit.id),
                    text: hit.title,
                    subtitle: hit.subtitle,
                    color: hit.color.unwrap_or(biome_style.color),
                    style: biome_style,
                });
                return;
            }
            if state.region.is_showing() {
                return;
            }

            // Biome title.
            if state.hide_biome(biomes_suppressed) {
                return;
            }
            let Some(biome) = level.client_biome(h, pos) else {
                return;
            };
            if underground && config::only_at_surface(host, Kind::Biome) {
                let underground_biome = UNDERGROUND_BIOMES.contains(&biome.as_str())
                    || level.biome_in_tag(h, &biome, UNDERGROUND_TAG) == Some(true);
                if !underground_biome {
                    return;
                }
            }
            if !biome_style.enabled
                || state.biome.cooldown > 0
                || state.biome.recently_shown(&biome)
                || state.lists.biomes.contains(&biome)
            {
                return;
            }
            let Some((text, color)) = biome_title(host, &biome, biome_style.color) else {
                return;
            };
            // No need to display if the title has not changed.
            if state.biome.displayed.as_deref() == Some(text.as_str()) {
                return;
            }
            state.biome.cooldown = config::biome_cooldown(host);
            state
                .biome
                .add_recent(config::biome_cache_size(host), biome.clone());
            pending.push(Pending {
                kind: TitleKind::Biome,
                id: biome,
                text,
                subtitle: String::new(),
                color,
                style: biome_style,
            });
        });
        pending
    }

    fn draw_title(
        draw: &mut dyn DrawContext,
        title: &Title,
        subtitle: Option<&str>,
        style: &Style,
        partial: f32,
        background: u32,
    ) {
        let Some(text) = title.displayed.as_deref() else {
            return;
        };
        if title.timer <= 0 || !style.size.is_finite() {
            return;
        }
        let opacity = opacity(title.timer, partial, style);
        if opacity <= 8 {
            return;
        }
        let argb = ((opacity as u32) << 24) | (title.color & 0xFF_FFFF);
        let backdrop = backdrop_argb(background, opacity);
        let screen = draw.size();
        let width = draw.text_width(text);
        let below = subtitle
            .filter(|s| !s.is_empty())
            .map(|s| (s, draw.text_width(s)));
        let mut line = |text: &str, size: f32, at: [f32; 2], width: f32| {
            if backdrop >> 24 != 0 {
                draw.fill(backdrop_rect(at, width, size), backdrop);
            }
            draw.text_scaled(text, at, size, argb, style.shadow);
        };
        line(text, style.size, origin(style, width, screen), width);
        if let Some((text, width)) = below {
            let size = style.size * SUBTITLE_SCALE;
            line(
                text,
                size,
                subtitle_origin(style, width, size, screen),
                width,
            );
        }
    }
}

#[mod_api::sunrise_mod]
impl Hooks for TravelersTitles {
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        config::register_settings(r);
        config::register_mod_config(r, &self.state);
    }

    fn register_client_commands(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut RegisterClientCommandsEvent<'_>,
    ) {
        commands::register(event.commands, &self.state);
    }

    /// `Minecraft.tick` head: every title counts down while the game runs.
    fn client_tick_pre(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPreEvent) {
        if !host.on(MOD_ID) || host.is_paused() {
            return;
        }
        with_state(&self.state, |state| {
            state.dimension.tick();
            state.biome.tick();
            state.region.tick();
        });
    }

    /// `LocalPlayer.tick` tail.
    fn client_tick_post(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPostEvent) {
        if !host.on(MOD_ID) || host.is_paused() {
            return;
        }
        self.player_tick(host);
    }

    fn client_player_logging_out(
        &self,
        _host: &mut dyn ClientHost,
        _event: &mut ClientPlayerLoggingOutEvent,
    ) {
        api::clear_all();
        with_state(&self.state, |state| {
            state.last_dimension = None;
            state.regions.clear();
            state.region.clear_timer();
        });
    }

    /// `DeltaTracker.getGameTimeDeltaPartialTick` for the frame, held while paused.
    fn render_frame_pre(&self, host: &mut dyn ClientHost, event: &mut RenderFramePreEvent) {
        if !host.on(MOD_ID) {
            return;
        }
        let partial = event.world_partial_tick;
        with_state(&self.state, |state| state.partial_tick = partial);
    }

    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        if !host.on(MOD_ID) || host.debug_overlay_visible() {
            return;
        }
        let dimension_style = config::read_style(host, Kind::Dimension);
        let biome_style = config::read_style(host, Kind::Biome);
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let partial = state.partial_tick;
        // `Options.getBackgroundColor(0.0)`: transparent while Text Background is "chat only".
        let background = host.gui_options().background_color(0.0);
        Self::draw_title(
            event.draw,
            &state.dimension,
            None,
            &dimension_style,
            partial,
            background,
        );
        let subtitle = state.region.is_showing().then_some(state.subtitle.as_str());
        Self::draw_title(
            event.draw,
            state.place_title(),
            subtitle,
            &biome_style,
            partial,
            background,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_no_region_the_biome_title_keeps_its_place() {
        let style = config::defaults(Kind::Biome);
        let mut state = State::default();
        state.show(TitleKind::Biome, "Plains".into(), String::new(), 0, &style);
        assert!(!state.regions.tick(None));
        state.region.tick();
        assert!(!state.region.is_showing());
        assert!(state.biome.is_showing());
        assert_eq!(state.place_title().displayed.as_deref(), Some("Plains"));
    }

    #[test]
    fn hiding_biome_titles_ends_the_biome_title_only() {
        let style = config::defaults(Kind::Biome);
        let mut state = State::default();
        state.show(
            TitleKind::Dimension,
            "Nether".into(),
            String::new(),
            0,
            &style,
        );
        state.show(TitleKind::Region, "Town".into(), String::new(), 0, &style);
        state.show(TitleKind::Biome, "Plains".into(), String::new(), 0, &style);
        assert!(!state.hide_biome(false));
        assert!(state.biome.is_showing());
        assert!(state.hide_biome(true));
        assert!(!state.biome.is_showing());
        assert!(state.dimension.is_showing());
        assert!(state.region.is_showing());
    }

    #[test]
    fn a_region_title_stops_the_biome_title_and_leaves_its_rules_alone() {
        let style = config::defaults(Kind::Biome);
        let mut state = State::default();
        state.show(TitleKind::Biome, "Plains".into(), String::new(), 0, &style);
        state.biome.cooldown = 40;
        state.biome.add_recent(5, "minecraft:plains".into());
        state.show(TitleKind::Region, "Town".into(), "Of A".into(), 0, &style);
        assert!(!state.biome.is_showing());
        assert_eq!(state.biome.cooldown, 40);
        assert!(state.biome.recently_shown("minecraft:plains"));
        assert_eq!(state.place_title().displayed.as_deref(), Some("Town"));
        assert_eq!(state.subtitle, "Of A");
    }
}
