//! Built-in Direction C theme palettes from the mainline theme table.
use super::{Colors, Theme, ThemeExtras};

const fn theme(
    id: &'static str,
    [zh, en, desc_zh, desc_en]: [&'static str; 4],
    [
        window,
        panel,
        hover,
        selected,
        line,
        text,
        muted,
        dim,
        faint,
        accent,
        track,
        scrim,
    ]: [u32; 12],
    [
        surface_raised,
        line_strong,
        danger,
        overlay,
        track_buffer,
        titlebar_bg,
        dock_bg,
        sidebar_bg,
        card_bg,
    ]: [u32; 9],
) -> Theme {
    Theme {
        id,
        zh,
        en,
        desc_zh,
        desc_en,
        colors: Colors {
            window,
            panel,
            hover,
            selected,
            line,
            text,
            muted,
            dim,
            faint,
            accent,
            track,
            scrim,
        },
        extras: ThemeExtras {
            surface_raised,
            line_strong,
            danger,
            overlay,
            track_buffer,
            titlebar_bg,
            dock_bg,
            sidebar_bg,
            card_bg,
        },
    }
}

pub(super) const THEMES: [Theme; 6] = [
    theme(
        "graphite",
        [
            "石墨模块",
            "Graphite Modular",
            "方向 C 默认硬朗深灰与信号橙 #FF5B1F",
            "Crisp dark graphite panels with signal orange #FF5B1F accents",
        ],
        [
            0x0e0f11, 0x15171a, 0x1f2226, 0x25292e, 0x2a2e33, 0xe6e8eb, 0xb9bec4, 0x9ba1a8,
            0x8e949d, 0xff5b1f, 0x5a616c, 0x00000099,
        ],
        [
            0x1a1d21, 0x3a3f46, 0xf05252, 0x15171ae6, 0x78808c, 0x1b1d20, 0x15171a, 0x15171a,
            0x0e0f11,
        ],
    ),
    theme(
        "oled",
        [
            "OLED 纯黑暗房",
            "OLED True Black",
            "纯黑 #000000 零漏光背景，适合暗室沉浸观影",
            "True black #000000 background for zero-glow darkroom viewing",
        ],
        [
            0x000000, 0x08090b, 0x171a20, 0x22262e, 0x242830, 0xe0e2e6, 0xb5bac2, 0x989ea7,
            0x8b919b, 0xff5b1f, 0x4f5663, 0x000000bb,
        ],
        [
            0x101216, 0x343a45, 0xf05252, 0x08090beb, 0x6e7787, 0x050506, 0x08090b, 0x08090b,
            0x000000,
        ],
    ),
    theme(
        "studio",
        [
            "胶片暖灰审片",
            "Warm Film Studio",
            "中性暖灰 #141312 与琥珀强调色 #E59934，适合摄影选片与审片",
            "Neutral warm charcoal #141312 with amber #E59934 for culling & review",
        ],
        [
            0x141312, 0x1c1a18, 0x262421, 0x302d29, 0x36322e, 0xeae6e1, 0xc9c3ba, 0xaca59b,
            0x9e9891, 0xe59934, 0x635d56, 0x09080799,
        ],
        [
            0x211f1c, 0x4a453f, 0xf05252, 0x1c1a18e6, 0x827b72, 0x23201e, 0x1c1a18, 0x1c1a18,
            0x141312,
        ],
    ),
    theme(
        "glacier",
        [
            "冰川高对比",
            "Glacier Contrast",
            "深海冷灰 #0B0E14 与冰蓝强调色 #38BDF8",
            "Cool deep slate #0B0E14 paired with ice blue #38BDF8 highlights",
        ],
        [
            0x0b0e14, 0x111620, 0x19202e, 0x222b3d, 0x263145, 0xecf2fa, 0xb5c1d3, 0x95a4ba,
            0x8897af, 0x38bdf8, 0x4d5e7a, 0x04070ca6,
        ],
        [
            0x151b27, 0x374661, 0xf05252, 0x111620e6, 0x6b7fa1, 0x161d2a, 0x111620, 0x111620,
            0x0b0e14,
        ],
    ),
    theme(
        "daylight",
        [
            "明亮日间审片",
            "Daylight Studio",
            "清透浅灰 #F5F6F8 与深橙强调色 #B83B0B，适合日间环境",
            "Clean light grey #F5F6F8 with burnt orange #B83B0B for bright rooms",
        ],
        [
            0xf5f6f8, 0xffffff, 0xeceef2, 0xe2e6ed, 0xd8dce3, 0x16181d, 0x3e4450, 0x525967,
            0x5c6471, 0xb83b0b, 0x919aa8, 0x0f172a66,
        ],
        [
            0xffffff, 0xbfc6d1, 0xc81e1e, 0xffffffeb, 0x747e8f, 0xeceef2, 0xffffff, 0xffffff,
            0xf5f6f8,
        ],
    ),
    theme(
        "paper",
        [
            "柔纸浅灰",
            "Warm Paper",
            "低眩光暖白纸感 #EFECE6 与暖琥珀强调色 #9A4406",
            "Low-glare warm paper #EFECE6 with amber #9A4406 accents",
        ],
        [
            0xefece6, 0xf8f6f1, 0xe6e2da, 0xdcd7cd, 0xd0c9bd, 0x1e1b18, 0x3f3a34, 0x555048,
            0x605950, 0x9a4406, 0x968e82, 0x1e1b1866,
        ],
        [
            0xfcfbf8, 0xb8b0a2, 0xc81e1e, 0xf8f6f1eb, 0x787065, 0xe6e2da, 0xf8f6f1, 0xf8f6f1,
            0xefece6,
        ],
    ),
];
