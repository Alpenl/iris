//! Optional Wasm enhancement for the declarative `example.amber-dial` workbench.
//!
//! The host renders the dial, arc seek range, rotating grooves and transport button
//! without any guest code. This plugin only answers `HostEvent::WorkbenchRegionRequest`
//! for the declared `marks` region with non-interactive chapter tick lines
//! (`HostCommand::SetWorkbenchRegion`). It never reacts to `Tick`, so it costs zero
//! per-frame wakeups; chapters come from host playback snapshots, which the host fills
//! only when the user granted `read_chapters`.
use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::{
        Color, DecorNode,
        v2::{
            ErrorCode, Generation, HostCommand, HostEvent, Id, enhance::Chapter,
            source::PlaybackSnapshot,
        },
    },
    serde_json::Value,
    workbench_view::set_workbench_region,
};

/// Region id declared in `assets/player.json`.
pub const MARKS_REGION: &str = "marks";
/// Logical canvas extent the arc geometry below is authored for.
const DIAL_EXTENT: f32 = 240.0;
/// Must match the `range` arc in `assets/player.json`.
const ARC_START_DEG: f32 = 135.0;
const ARC_SWEEP_DEG: f32 = 270.0;
const TICK_INNER_RADIUS: f32 = 84.0;
const TICK_OUTER_RADIUS: f32 = 108.0;
const TICK_WIDTH: f32 = 2.0;
const MAX_MARKS: usize = 64;
/// Key for events delivered outside a `HostEvent::Window` envelope.
const UNSCOPED: Id = Id(0);

#[derive(Default)]
pub struct ChapterMarks {
    chapters: BTreeMap<Id, Vec<Chapter>>,
}

impl ChapterMarks {
    pub fn event(&mut self, event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
        self.scoped(UNSCOPED, event)
    }

    fn scoped(
        &mut self,
        window: Id,
        event: HostEvent<Value>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::Window { window, body, .. } => self.scoped(window, *body),
            HostEvent::WindowOpened { snapshot } => {
                self.remember(window, snapshot.as_ref());
                Ok(Vec::new())
            }
            HostEvent::MediaOpened { snapshot, .. } | HostEvent::StateChanged { snapshot, .. } => {
                self.remember(window, Some(&snapshot));
                Ok(Vec::new())
            }
            HostEvent::MediaClosed { .. } => {
                self.chapters.remove(&window);
                Ok(Vec::new())
            }
            HostEvent::WindowClosed { window } => {
                self.chapters.remove(&window);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                self.chapters.clear();
                Ok(Vec::new())
            }
            HostEvent::WorkbenchRegionRequest {
                region_id,
                width,
                height,
                generation,
                duration,
                ..
            } => {
                if region_id != MARKS_REGION {
                    return Ok(Vec::new());
                }
                let chapters = self.chapters.get(&window).map_or(&[][..], Vec::as_slice);
                Ok(vec![marks_command(
                    generation, width, height, duration, chapters,
                )])
            }
            _ => Ok(Vec::new()),
        }
    }

    fn remember(&mut self, window: Id, snapshot: Option<&PlaybackSnapshot>) {
        match snapshot {
            Some(snap) => {
                self.chapters.insert(window, snap.chapters.clone());
            }
            None => {
                self.chapters.remove(&window);
            }
        }
    }
}

/// Builds the region update; an empty node list restores the declarative fallback ticks.
pub fn marks_command(
    generation: Generation,
    width: f32,
    height: f32,
    duration_secs: f64,
    chapters: &[Chapter],
) -> HostCommand {
    set_workbench_region(
        MARKS_REGION,
        generation,
        chapter_tick_nodes(width, height, duration_secs, chapters),
    )
}

/// Sorted, de-duplicated tick lines on the dial arc for every chapter strictly inside
/// `(0, duration)`, scaled from the 240 px authoring canvas to the requested region size.
pub fn chapter_tick_nodes(
    width: f32,
    height: f32,
    duration_secs: f64,
    chapters: &[Chapter],
) -> Vec<DecorNode> {
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
        || !duration_secs.is_finite()
        || duration_secs <= 0.0
    {
        return Vec::new();
    }
    let duration_ms = duration_secs * 1000.0;
    let scale = width.min(height) / DIAL_EXTENT;
    let (cx, cy) = (width / 2.0, height / 2.0);
    let mut starts: Vec<u64> = chapters
        .iter()
        .map(|c| c.start_ms.0)
        .filter(|&ms| ms > 0 && (ms as f64) < duration_ms)
        .collect();
    starts.sort_unstable();
    starts.dedup();
    starts.truncate(MAX_MARKS);
    starts
        .into_iter()
        .map(|ms| {
            let ratio = (ms as f64 / duration_ms) as f32;
            let rad = (ARC_START_DEG + ARC_SWEEP_DEG * ratio).to_radians();
            let (cos, sin) = (rad.cos(), rad.sin());
            DecorNode::Line {
                x1: cx + cos * TICK_INNER_RADIUS * scale,
                y1: cy + sin * TICK_INNER_RADIUS * scale,
                x2: cx + cos * TICK_OUTER_RADIUS * scale,
                y2: cy + sin * TICK_OUTER_RADIUS * scale,
                width: TICK_WIDTH,
                color: Color::Accent,
                opacity: 0.9,
            }
        })
        .collect()
}

iris_plugin_sdk::export_typed_plugin!(ChapterMarks, |plugin, event| plugin.event(event));

#[cfg(test)]
mod tests {
    use super::{ChapterMarks, MARKS_REGION, chapter_tick_nodes};
    use iris_plugin_sdk::{
        api::{
            DecorNode, ViewNode, WorkbenchViewDoc,
            v2::{
                Capability, Generation, HostCommand, HostEvent, Id, Manifest, WireU64,
                enhance::Chapter, source::PlaybackSnapshot,
            },
            validate_decor_nodes,
        },
        testing::{scoped_event, workbench_region_request},
    };

    fn chapter(start_ms: u64, title: &str) -> Chapter {
        Chapter {
            start_ms: WireU64(start_ms),
            title: title.into(),
        }
    }

    fn opened(chapters: Vec<Chapter>) -> HostEvent<iris_plugin_sdk::serde_json::Value> {
        HostEvent::MediaOpened {
            generation: Generation::default(),
            snapshot: PlaybackSnapshot {
                duration: 240.0,
                chapters,
                ..PlaybackSnapshot::default()
            },
        }
    }

    fn generation() -> Generation {
        Generation {
            media: Id(3),
            seek: Id(0),
            context: Id(1),
        }
    }

    #[test]
    fn region_request_emits_sorted_deduplicated_ticks_inside_duration() {
        let mut plugin = ChapterMarks::default();
        let chapters = vec![
            chapter(180_000, "C"),
            chapter(0, "Intro"),
            chapter(60_000, "A"),
            chapter(60_000, "A again"),
            chapter(120_000, "B"),
            chapter(900_000, "beyond end"),
        ];
        assert!(
            plugin
                .event(scoped_event(1, Generation::default(), opened(chapters)))
                .unwrap()
                .is_empty()
        );
        let request =
            workbench_region_request(MARKS_REGION, 240.0, 240.0, generation(), 30.0, 240.0, false);
        let cmds = plugin
            .event(scoped_event(1, generation(), request))
            .unwrap();
        let [
            HostCommand::SetWorkbenchRegion {
                region_id,
                generation: gen_out,
                nodes,
            },
        ] = cmds.as_slice()
        else {
            panic!("expected one SetWorkbenchRegion, got {cmds:?}");
        };
        assert_eq!(region_id, MARKS_REGION);
        assert_eq!(*gen_out, generation());
        assert_eq!(
            nodes.len(),
            3,
            "0 ms and out-of-range chapters are skipped, duplicates merged"
        );
        assert!(validate_decor_nodes(nodes).is_ok());
        // 120 s of 240 s sits at the top of the dial (270 deg): x == center, y above center.
        let DecorNode::Line { x1, y1, y2, .. } = nodes[1] else {
            panic!("expected line");
        };
        assert!((x1 - 120.0).abs() < 1e-3);
        assert!((y1 - (120.0 - 84.0)).abs() < 1e-3);
        assert!((y2 - (120.0 - 108.0)).abs() < 1e-3);
        // Ascending chapter order maps to ascending arc angle (clockwise from 135 deg).
        let DecorNode::Line { x1: first_x, .. } = nodes[0] else {
            panic!("expected line");
        };
        let DecorNode::Line { x1: last_x, .. } = nodes[2] else {
            panic!("expected line");
        };
        assert!(first_x < 120.0 && last_x > 120.0);
    }

    #[test]
    fn ticks_never_run_per_frame_and_other_regions_are_ignored() {
        let mut plugin = ChapterMarks::default();
        plugin
            .event(scoped_event(
                1,
                Generation::default(),
                opened(vec![chapter(60_000, "A")]),
            ))
            .unwrap();
        for position in [1.0, 2.0, 3.0] {
            let tick = HostEvent::Tick {
                generation: Generation::default(),
                position,
                duration: 240.0,
                paused: false,
            };
            assert!(
                plugin
                    .event(scoped_event(1, Generation::default(), tick))
                    .unwrap()
                    .is_empty()
            );
        }
        let other =
            workbench_region_request("tonearm", 240.0, 240.0, generation(), 0.0, 240.0, false);
        assert!(
            plugin
                .event(scoped_event(1, generation(), other))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn missing_chapters_or_duration_clears_region_back_to_fallback() {
        let mut plugin = ChapterMarks::default();
        plugin
            .event(scoped_event(
                1,
                Generation::default(),
                opened(vec![chapter(60_000, "A")]),
            ))
            .unwrap();
        // Window 2 never received chapters: its request clears to the fallback.
        let request =
            workbench_region_request(MARKS_REGION, 240.0, 240.0, generation(), 0.0, 240.0, false);
        let cmds = plugin
            .event(scoped_event(2, generation(), request))
            .unwrap();
        assert!(matches!(
            cmds.as_slice(),
            [HostCommand::SetWorkbenchRegion { nodes, .. }] if nodes.is_empty()
        ));
        assert!(chapter_tick_nodes(240.0, 240.0, f64::NAN, &[chapter(1_000, "x")]).is_empty());
        assert!(chapter_tick_nodes(0.0, 240.0, 10.0, &[chapter(1_000, "x")]).is_empty());
        // Media close forgets the window's chapters.
        plugin
            .event(scoped_event(
                1,
                Generation::default(),
                HostEvent::MediaClosed {
                    generation: Generation::default(),
                },
            ))
            .unwrap();
        let request =
            workbench_region_request(MARKS_REGION, 240.0, 240.0, generation(), 0.0, 240.0, false);
        let cmds = plugin
            .event(scoped_event(1, generation(), request))
            .unwrap();
        assert!(matches!(
            cmds.as_slice(),
            [HostCommand::SetWorkbenchRegion { nodes, .. }] if nodes.is_empty()
        ));
    }

    #[test]
    fn ticks_scale_to_region_size_and_cap_node_count() {
        let many: Vec<Chapter> = (1..500).map(|i| chapter(i * 1000, "c")).collect();
        let nodes = chapter_tick_nodes(480.0, 480.0, 600.0, &many);
        assert_eq!(nodes.len(), 64);
        assert!(validate_decor_nodes(&nodes).is_ok());
        let DecorNode::Line { x1, y1, .. } = nodes[0] else {
            panic!("expected line");
        };
        let radius = ((x1 - 240.0).powi(2) + (y1 - 240.0).powi(2)).sqrt();
        assert!((radius - 168.0).abs() < 1e-2, "inner radius scales 84 * 2");
    }

    #[test]
    fn manifest_requests_only_read_chapters_and_declares_marks_region() {
        let manifest: Manifest =
            iris_plugin_sdk::serde_json::from_str(include_str!("../plugin.json")).unwrap();
        manifest.validate().unwrap();
        assert_eq!(manifest.api_version.as_deref(), Some("0.0.9"));
        assert!(
            manifest
                .check_api_compatibility(iris_plugin_sdk::api::PLUGIN_API_VERSION)
                .is_compatible()
        );
        assert_eq!(manifest.permissions, vec![Capability::ReadChapters]);
        let view: WorkbenchViewDoc =
            iris_plugin_sdk::serde_json::from_str(include_str!("../assets/player.json")).unwrap();
        fn has_region(node: &ViewNode) -> bool {
            match node {
                ViewNode::Region { id, .. } => id == super::MARKS_REGION,
                ViewNode::Canvas { children, .. }
                | ViewNode::Flow { children, .. }
                | ViewNode::Pages { children, .. } => children.iter().any(has_region),
                _ => false,
            }
        }
        assert!(has_region(&view.root));
    }
}
