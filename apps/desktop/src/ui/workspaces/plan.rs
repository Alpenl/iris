//! Reduce a validated workbench to existing Iris controls. No action accepts
//! a plugin-supplied destination, callback, script or playback target.
use crate::ui::{
    kit::{Appearance, Colors},
    semantic_control::{ControlSource, SemanticControlDescriptor, validate_semantic_control},
};
use iris_app::shortcuts::Command;
use iris_plugin_host::{
    BUILTIN_THEME_IDS, Capability, FlowDirection, HostSupport, PresetThemeSpec, ThemeMode,
    UiThemeSpec, ViewAction, ViewBinding, ViewNode, WorkbenchViewDoc,
    grants::{Access, Requester, Scope},
    manifest::{ManifestIndex, Registration},
    session::{Configuration, Session},
};
use std::time::{Duration, Instant};

const THEME_TERM: Duration = Duration::from_secs(60 * 60);
const MISSING: &str = "安装或授权已变化，请重新查看。";
const UNSUPPORTED: &str = "当前窗口不支持这份布局，已保留原有设置。";

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct Surface {
    /// A multi-page document can preview only its single player page.
    pub player_page: Option<String>,
    pub commands: Vec<Command>,
    pub left: bool,
    pub content: bool,
    pub position: Option<usize>,
    pub duration: Option<usize>,
    pub tools: bool,
    pub gap: f32,
}

impl Surface {
    pub(in crate::ui) fn read(doc: &WorkbenchViewDoc) -> Option<Self> {
        let (root, player_page) = match &doc.root {
            ViewNode::Pages { children, .. } => {
                // The start page can be a browser. Count *all* viewport
                // pages before reducing one, including unsupported layouts.
                let mut candidates = children.iter().filter(|page| contains_viewport(page));
                let page = candidates.next()?;
                if candidates.next().is_some() {
                    return None;
                }
                (page, Some(page.id()?.to_owned()))
            }
            root => (root, None),
        };
        let ViewNode::Flow {
            children,
            direction,
            gap,
            ..
        } = root
        else {
            return None;
        };
        let mut view = Self {
            player_page,
            commands: Vec::new(),
            left: *direction == FlowDirection::Row
                && matches!(children.first(), Some(ViewNode::ContentPanel { .. })),
            content: false,
            position: None,
            duration: None,
            tools: false,
            gap: gap.unwrap_or(6.).clamp(3., 12.),
        };
        let mut viewport = false;
        view.visit(root, &mut viewport)?;
        (viewport && (!view.commands.is_empty() || view.content)).then_some(view)
    }

    fn visit(&mut self, node: &ViewNode, viewport: &mut bool) -> Option<()> {
        match node {
            ViewNode::Flow { children, .. } => {
                for child in children {
                    self.visit(child, viewport)?;
                }
            }
            ViewNode::Viewport { .. } if !*viewport => *viewport = true,
            ViewNode::ContentPanel { .. } if !self.content => self.content = true,
            // Preserve the readout's position relative to the approved host
            // buttons. The value is painted natively and never sent to a guest.
            ViewNode::Text {
                bind: Some(ViewBinding::PlaybackPosition),
                ..
            } => self.position = Some(self.commands.len()),
            ViewNode::Text {
                bind: Some(ViewBinding::PlaybackDuration),
                ..
            } => self.duration = Some(self.commands.len()),
            ViewNode::Slot { accept, .. } if accept == "media.tools" => self.tools = true,
            // These page-specific controls have no native preview. Drop
            // their labels and destinations together. A targeted direct
            // action or component invocation still rejects the entire page.
            ViewNode::Button {
                action:
                    ViewAction::NavigateBack
                    | ViewAction::NavigateTo
                    | ViewAction::OpenAuxiliary
                    | ViewAction::ChooseSubtitle
                    | ViewAction::TranslateTrack
                    | ViewAction::ChooseVariant
                    | ViewAction::RetryStream,
                ..
            }
            | ViewNode::Text { .. }
            | ViewNode::TimedText { .. }
            | ViewNode::Range {
                bind: ViewBinding::PlaybackPosition,
                action: ViewAction::SeekAbsolute,
                ..
            } if self.player_page.is_some() => {}
            ViewNode::Button {
                action,
                target: None,
                folder_target: None,
                source: None,
                ..
            } => {
                let command = match action {
                    ViewAction::TogglePlayback => Command::TogglePause,
                    ViewAction::ToggleFullscreen => Command::ToggleFullscreen,
                    ViewAction::OpenPrevious => Command::OpenPrev,
                    ViewAction::OpenNext => Command::OpenNext,
                    ViewAction::ToggleMute => Command::ToggleMute,
                    ViewAction::CyclePlaybackMode => Command::CyclePlaybackMode,
                    _ => return None,
                };
                let descriptor = SemanticControlDescriptor::new(
                    command.id(),
                    command.en(),
                    ControlSource::Declarative,
                    None,
                );
                validate_semantic_control(&descriptor).ok()?;
                if !self.commands.contains(&command) {
                    self.commands.push(command);
                }
            }
            _ => return None,
        }
        Some(())
    }
}

fn contains_viewport(node: &ViewNode) -> bool {
    match node {
        ViewNode::Viewport { .. } => true,
        ViewNode::Flow { children, .. }
        | ViewNode::Canvas { children, .. }
        | ViewNode::Pages { children, .. } => children.iter().any(contains_viewport),
        // Validation forbids viewports in templates and region fallbacks.
        _ => false,
    }
}

fn rgb(value: &Option<String>, base: u32) -> u32 {
    let Some(raw) = value.as_deref().and_then(|s| s.strip_prefix('#')) else {
        return base;
    };
    let raw = if raw.len() == 8
        && raw
            .get(6..)
            .is_some_and(|end| end.eq_ignore_ascii_case("ff"))
    {
        &raw[..6]
    } else {
        raw
    };
    if raw.len() != 6 {
        return base;
    }
    u32::from_str_radix(raw, 16).unwrap_or(base)
}

fn luminance(color: u32) -> f64 {
    let linear = |value: u32| {
        let c = f64::from(value & 255) / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    linear(color >> 16) * 0.2126 + linear(color >> 8) * 0.7152 + linear(color) * 0.0722
}

fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn palette(host: Colors, spec: &UiThemeSpec) -> Option<Colors> {
    // A partial dark theme on a light window (or the reverse) must inherit
    // readable text and hover colors before the normal contrast checks.
    let base = match (spec.mode, luminance(host.window) >= 0.5) {
        (Some(ThemeMode::Dark), true) => builtin("graphite")?,
        (Some(ThemeMode::Light), false) => builtin("daylight")?,
        _ => host,
    };
    let colors = Colors {
        window: rgb(&spec.window_bg, base.window),
        panel: rgb(&spec.panel, base.panel),
        hover: rgb(&spec.hover, base.hover),
        selected: rgb(&spec.selected, base.selected),
        line: rgb(&spec.line, base.line),
        text: rgb(&spec.text, base.text),
        muted: rgb(&spec.text_muted, base.muted),
        dim: rgb(&spec.text_dim, base.dim),
        faint: rgb(&spec.text_faint, base.faint),
        accent: rgb(&spec.accent, base.accent),
        track: rgb(&spec.timeline_track, base.track),
        // A package cannot weaken the dimming behind a trusted host dialog.
        scrim: host.scrim,
    };
    [colors.window, colors.panel, colors.hover, colors.selected]
        .into_iter()
        .all(|bg| {
            contrast(colors.text, bg) >= 4.5
                && contrast(colors.muted, bg) >= 3.0
                && contrast(colors.accent, bg) >= 3.0
        })
        .then_some(colors)
}

fn builtin(id: &str) -> Option<Colors> {
    builtin_appearance(id).map(Appearance::colors)
}

pub(super) fn builtin_appearance(id: &str) -> Option<Appearance> {
    BUILTIN_THEME_IDS
        .iter()
        .find(|candidate| **candidate == id)
        .and_then(|canonical| Appearance::default().with_theme(canonical))
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct Plan {
    pub owner: Registration,
    pub surface: Option<Surface>,
    pub directory: Option<bool>,
    pub colors: Option<Colors>,
    pub theme_id: Option<&'static str>,
    pub needs_theme: bool,
    pub skipped: bool,
    pub theme_only: bool,
}

impl Plan {
    /// An appearance swatch asks only for this installation's colors. Even
    /// when the same manifest provides a preset, leave its layout untouched.
    pub(in crate::ui) fn theme(
        index: &ManifestIndex,
        owner: &Registration,
        base: Colors,
    ) -> Result<Self, &'static str> {
        let manifest = index.get(owner).ok_or(MISSING)?;
        if manifest.entry.is_some() || !manifest.permissions.contains(&Capability::UiTheme) {
            return Err(UNSUPPORTED);
        }
        let colors = manifest
            .theme
            .as_ref()
            .and_then(|spec| palette(base, spec))
            .ok_or(UNSUPPORTED)?;
        Ok(Self {
            owner: owner.clone(),
            surface: None,
            directory: None,
            colors: Some(colors),
            theme_id: None,
            needs_theme: true,
            skipped: false,
            theme_only: true,
        })
    }

    pub(in crate::ui) fn review(
        index: &ManifestIndex,
        owner: &Registration,
        surface: Option<&Surface>,
        base: Colors,
    ) -> Result<Self, &'static str> {
        let manifest = index.get(owner).ok_or(MISSING)?;
        if manifest.entry.is_some() {
            return Err("当前入口只允许纯配置插件。");
        }
        let preset = manifest.preset.as_ref();
        let layout = preset.and_then(|p| p.layout.as_ref());
        let directory = layout.and_then(|l| l.directory_open);
        let choice = layout.and_then(|l| l.theme.as_ref());
        let needs_theme = matches!(choice, Some(PresetThemeSpec::SelfTheme))
            || (preset.is_none() && manifest.theme.is_some());
        let (colors, theme_id) = match choice {
            Some(PresetThemeSpec::Builtin(id)) => (
                builtin(id),
                builtin_appearance(id).map(Appearance::theme_id),
            ),
            _ if needs_theme && manifest.permissions.contains(&Capability::UiTheme) => (
                manifest.theme.as_ref().and_then(|spec| palette(base, spec)),
                None,
            ),
            _ => (None, None),
        };
        let surface = manifest.workbench.as_ref().and(surface).cloned();
        let skipped = manifest.workbench.as_ref().is_some_and(|work| {
            surface
                .as_ref()
                .is_none_or(|view| view.tools || view.player_page.is_some())
                || work.window.is_some()
                || !work.auxiliary.is_empty()
        }) || preset
            .is_some_and(|p| p.playback.is_some() || p.open_source_id.is_some())
            || layout.is_some_and(|l| {
                let mut other = l.clone();
                other.directory_open = None;
                other.theme = None;
                other != Default::default()
            })
            || ((choice.is_some() || needs_theme) && colors.is_none());
        if surface.is_none() && directory.is_none() && colors.is_none() {
            return Err(UNSUPPORTED);
        }
        Ok(Self {
            owner: owner.clone(),
            surface,
            directory,
            colors,
            theme_id,
            needs_theme: needs_theme && colors.is_some(),
            skipped,
            theme_only: false,
        })
    }

    /// No Session is created until the user accepts the exact proposal.
    pub(in crate::ui) fn accept(
        &self,
        index: &ManifestIndex,
        scope: Scope,
        allow_theme: bool,
    ) -> Result<(Session, Configuration, Option<Instant>), &'static str> {
        if self.needs_theme && !allow_theme {
            return Err("未同意本窗主题权限，已保留当前设置。");
        }
        let Scope::Normal { window, view, .. } = scope else {
            return Err(MISSING);
        };
        let mut session = Session::enabled(self.owner.clone(), scope);
        let mut deadline = None;
        let grant = if self.needs_theme {
            let expires = Instant::now() + THEME_TERM;
            let access = Access::local(Capability::UiTheme, Requester::User, window, view);
            session
                .grant(index, Requester::User, access, expires)
                .map_err(|_| MISSING)?;
            deadline = Some(expires);
            Some(access)
        } else {
            None
        };
        let resolved = index
            .resolve(
                &self.owner,
                &session,
                HostSupport {
                    wasm: false,
                    capabilities: &[Capability::UiTheme],
                },
            )
            .map_err(|_| MISSING)?;
        if self.surface.is_some() {
            resolved.workspace().map_err(|_| MISSING)?;
        }
        if self.needs_theme {
            resolved.theme().map_err(|_| MISSING)?;
        }
        if !self.theme_only && index.get(&self.owner).is_some_and(|m| m.preset.is_some()) {
            let spec = resolved.preset(None).map_err(|_| MISSING)?.spec;
            if spec.layout.as_ref().and_then(|l| l.directory_open) != self.directory
                || (self.needs_theme
                    && spec.layout.as_ref().and_then(|l| l.theme.as_ref())
                        != Some(&PresetThemeSpec::SelfTheme))
            {
                return Err(MISSING);
            }
        }
        let binding = session.configuration(index, grant).map_err(|_| MISSING)?;
        Ok((session, binding, deadline))
    }
}

#[cfg(test)]
mod tests;
