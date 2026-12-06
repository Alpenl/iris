use iris_plugin_sdk::{
    api::{Color, OverlayNode, TextAlign, v2::HostCommand},
    ui::{SectionBuilder, SidebarBuilder, StatusBadgeBuilder, button_spec, toast},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum GuideMode {
    #[default]
    Off,
    RuleOfThirds,
    GoldenRatio,
    Crosshair,
    Cinema239,
    ActionSafe,
}

impl GuideMode {
    pub fn as_key(self) -> &'static str {
        match self {
            GuideMode::Off => "off",
            GuideMode::RuleOfThirds => "thirds",
            GuideMode::GoldenRatio => "golden",
            GuideMode::Crosshair => "cross",
            GuideMode::Cinema239 => "cinema",
            GuideMode::ActionSafe => "safe",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        match s {
            "off" => Some(GuideMode::Off),
            "thirds" => Some(GuideMode::RuleOfThirds),
            "golden" => Some(GuideMode::GoldenRatio),
            "cross" => Some(GuideMode::Crosshair),
            "cinema" => Some(GuideMode::Cinema239),
            "safe" => Some(GuideMode::ActionSafe),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            GuideMode::Off => GuideMode::RuleOfThirds,
            GuideMode::RuleOfThirds => GuideMode::GoldenRatio,
            GuideMode::GoldenRatio => GuideMode::Crosshair,
            GuideMode::Crosshair => GuideMode::Cinema239,
            GuideMode::Cinema239 => GuideMode::ActionSafe,
            GuideMode::ActionSafe => GuideMode::Off,
        }
    }

    fn label(self) -> &'static str {
        match self {
            GuideMode::Off => "关闭",
            GuideMode::RuleOfThirds => "三分线",
            GuideMode::GoldenRatio => "黄金分割",
            GuideMode::Crosshair => "中心十字",
            GuideMode::Cinema239 => "2.39:1 参考框",
            GuideMode::ActionSafe => "安全区 90/80%",
        }
    }

    fn nodes(self) -> Vec<OverlayNode> {
        match self {
            GuideMode::Off => Vec::new(),
            GuideMode::RuleOfThirds => vec![OverlayNode::Grid {
                cols: 3,
                rows: 3,
                color: Color::White,
                opacity: 0.45,
            }],
            GuideMode::GoldenRatio => vec![
                OverlayNode::Line {
                    x1: 0.382,
                    y1: 0.0,
                    x2: 0.382,
                    y2: 1.0,
                    color: Color::Accent,
                    width: 1.0,
                    opacity: 0.55,
                },
                OverlayNode::Line {
                    x1: 0.618,
                    y1: 0.0,
                    x2: 0.618,
                    y2: 1.0,
                    color: Color::Accent,
                    width: 1.0,
                    opacity: 0.55,
                },
                OverlayNode::Line {
                    x1: 0.0,
                    y1: 0.382,
                    x2: 1.0,
                    y2: 0.382,
                    color: Color::Accent,
                    width: 1.0,
                    opacity: 0.55,
                },
                OverlayNode::Line {
                    x1: 0.0,
                    y1: 0.618,
                    x2: 1.0,
                    y2: 0.618,
                    color: Color::Accent,
                    width: 1.0,
                    opacity: 0.55,
                },
            ],
            GuideMode::Crosshair => vec![OverlayNode::Crosshair {
                x: 0.5,
                y: 0.5,
                size: 0.08,
                color: Color::Accent,
                opacity: 0.85,
            }],
            GuideMode::Cinema239 => {
                // 2.39:1 frame centered inside a 16:9 viewport (~12.8% matte top/bottom).
                vec![
                    OverlayNode::Box {
                        x: 0.0,
                        y: 0.128,
                        w: 1.0,
                        h: 0.744,
                        fill: None,
                        border: Some(Color::Accent),
                        border_width: 1.0,
                        radius: 0.0,
                        opacity: 0.75,
                    },
                    OverlayNode::Text {
                        x: 0.015,
                        y: 0.14,
                        text: "2.39:1 SCOPE".into(),
                        size: 11.0,
                        color: Color::Accent,
                        bg: Some(Color::Dark),
                        mono: true,
                        align: TextAlign::Left,
                        opacity: 0.9,
                        bold: false,
                        border: None,
                        bg_radius: None,
                        padding: None,
                        max_width: None,
                    },
                ]
            }
            GuideMode::ActionSafe => vec![
                OverlayNode::Box {
                    x: 0.05,
                    y: 0.05,
                    w: 0.90,
                    h: 0.90,
                    fill: None,
                    border: Some(Color::White),
                    border_width: 1.0,
                    radius: 0.0,
                    opacity: 0.5,
                },
                OverlayNode::Box {
                    x: 0.10,
                    y: 0.10,
                    w: 0.80,
                    h: 0.80,
                    fill: None,
                    border: Some(Color::Dim),
                    border_width: 1.0,
                    radius: 0.0,
                    opacity: 0.45,
                },
                OverlayNode::Text {
                    x: 0.06,
                    y: 0.06,
                    text: "SAFE 90% / 80%".into(),
                    size: 11.0,
                    color: Color::White,
                    bg: Some(Color::Dark),
                    mono: true,
                    align: TextAlign::Left,
                    opacity: 0.9,
                    bold: false,
                    border: None,
                    bg_radius: None,
                    padding: None,
                    max_width: None,
                },
            ],
        }
    }
}

#[derive(Default)]
pub(super) struct GuidesView {
    pub mode: GuideMode,
}

impl GuidesView {
    pub fn sync_ui(&self, persist_and_announce: bool) -> Vec<HostCommand> {
        let mut cmds = Vec::new();
        let nodes = self.mode.nodes();
        if nodes.is_empty() {
            cmds.push(HostCommand::SetOverlay { nodes: Vec::new() });
            cmds.push(HostCommand::SetStatus { badge: None });
        } else {
            cmds.push(HostCommand::SetOverlay { nodes });
            cmds.push(
                StatusBadgeBuilder::new("guide-badge", self.mode.label())
                    .tooltip("构图辅助线 · 点击切换")
                    .accent(true)
                    .action("cycle")
                    .into_command(),
            );
        }
        cmds.push(
            SidebarBuilder::new("构图辅助线")
                .section(
                    SectionBuilder::new("矢量参考线（仅叠加，不改像素）")
                        .stat("当前模式", self.mode.label(), self.mode != GuideMode::Off)
                        .button_group(vec![
                            button_spec("关闭", "off", self.mode == GuideMode::Off),
                            button_spec("三分线", "thirds", self.mode == GuideMode::RuleOfThirds),
                            button_spec("黄金分割", "golden", self.mode == GuideMode::GoldenRatio),
                        ])
                        .button_group(vec![
                            button_spec("十字", "cross", self.mode == GuideMode::Crosshair),
                            button_spec("2.39:1", "cinema", self.mode == GuideMode::Cinema239),
                            button_spec("安全区", "safe", self.mode == GuideMode::ActionSafe),
                        ]),
                )
                .into_command(),
        );
        if persist_and_announce {
            cmds.push(toast(format!("构图辅助线 · {}", self.mode.label())));
        }
        cmds
    }
}
