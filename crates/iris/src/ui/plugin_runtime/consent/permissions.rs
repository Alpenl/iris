//! Compare the new request with the installed grants, never with the old request.
use std::collections::{BTreeMap, BTreeSet};

use iris_api::v2::{
    Capability::{self, *},
    Manifest, NetworkDeclaration, SubtitleTransferMode, SubtitleTransferSpec,
    enhance::SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES,
};
use iris_core::locale::UiLocale;
use iris_plugin_host::Installed;

#[derive(Default)]
pub(super) struct Permissions {
    pub attention: Vec<Row>,
    pub other: Vec<Row>,
    pub existing: Vec<Row>,
    pub removed: Vec<Row>,
}

pub(super) struct Row {
    pub label: String,
    pub details: Vec<String>,
}

fn label(loc: UiLocale, cap: Capability) -> &'static str {
    match cap {
        NetHttp => "HTTP / HTTPS",
        NetWs => "WebSocket",
        NetTcp => "TCP",
        ReadLocalFiles => loc.pick(
            "读取本机文件，不会改动",
            "Read local files without changing them",
        ),
        ReadMediaAudio => loc.pick(
            "听到正在播放的本地音轨",
            "Hear the selected audio track of the current local file",
        ),
        UiTextChanges => loc.pick(
            "看到你在插件里输入的文字",
            "See text as you type in this plugin",
        ),
        Secrets => loc.pick(
            "保存和读取它自己的登录信息",
            "Save and read its own sign-in details",
        ),
        UploadSelection => loc.pick(
            "上传选中的文件，每次都会问",
            "Upload selected files, asking each time",
        ),
        TranscribeAudio => loc.pick(
            "把声音发去转写，每次都会问",
            "Send audio for transcription, asking each time",
        ),
        SubtitleTranslate => loc.pick(
            "翻译整条字幕，每次都会问",
            "Translate a whole subtitle track, asking each time",
        ),
        ControlPlayback => loc.pick("控制播放", "Control playback"),
        Annotations => loc.pick("查看和修改你的标记", "View and edit your markers"),
        ReadState => loc.pick("知道你在播放什么", "See what you’re playing"),
        ReadChapters => loc.pick("读取章节标记", "Read chapter markers"),
        MediaSource => loc.pick("在「文件」里加一个来源", "Add a source to Files"),
        UrlResolver => loc.pick("打开它认识的网址", "Open links it recognizes"),
        MediaEnhance => loc.pick(
            "给影片加字幕、音轨或章节",
            "Add subtitles, audio tracks or chapters",
        ),
        InsertVideoFrame => loc.pick(
            "点击时把画面放进笔记",
            "Insert a frame into notes when you click",
        ),
        ReadSubtitleCue => loc.pick(
            "点击时把字幕放进笔记",
            "Insert subtitles into notes when you click",
        ),
        Notifications => loc.pick("显示通知", "Show notifications"),
        UiSidebar => loc.pick("侧栏", "sidebar"),
        UiStatus => loc.pick("状态区", "status area"),
        UiOverlay => loc.pick("画面", "video"),
        UiToolbar => loc.pick("控制栏", "controls"),
        UiModal => loc.pick("对话框", "dialogs"),
        UiDockPanel => loc.pick("可独立打开的面板", "detachable panels"),
        UiTheme => loc.pick("提供一套主题", "Provide a theme"),
    }
}

const NETWORK: &[Capability] = &[NetHttp, NetWs, NetTcp];
const SURFACES: &[Capability] = &[
    UiSidebar,
    UiStatus,
    UiOverlay,
    UiToolbar,
    UiModal,
    UiDockPanel,
];

// A rule is a cross product. Compare the actual (scheme, host, port) tuples so a
// reordered or split rule doesn't count as an extra site. None denotes net_public.
type Destinations<'a> = BTreeMap<(Option<&'a str>, &'a str), BTreeSet<u16>>;

fn destinations<'a>(
    network: &'a NetworkDeclaration,
    caps: &BTreeSet<Capability>,
) -> Destinations<'a> {
    let mut result = Destinations::<'a>::new();
    let mut add = |scheme: &'static str, rules: &'a [iris_api::v2::HostRule]| {
        if network.net_public && !matches!(scheme, "tcp" | "tls") {
            let ports = result.entry((None, scheme)).or_default();
            ports.extend([80, 443]);
            ports.extend(&network.public_ports);
        }
        for rule in rules {
            if rule.schemes.iter().any(|s| s == scheme) {
                result
                    .entry((Some(rule.host.as_str()), scheme))
                    .or_default()
                    .extend(&rule.ports);
            }
        }
    };
    if caps.contains(&NetHttp) {
        add("http", &network.net_hosts);
        add("https", &network.net_hosts);
    }
    if caps.contains(&NetWs) {
        add("ws", &network.net_hosts);
        add("wss", &network.net_hosts);
    }
    if caps.contains(&NetTcp) {
        add("tcp", &network.tcp_targets);
        add("tls", &network.tcp_targets);
    }
    result
}

fn network_lines<'a>(
    loc: UiLocale,
    current: &Destinations<'a>,
    prior: &Destinations<'a>,
    shared: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    for (&(host, scheme), ports) in current {
        let previous = prior.get(&(host, scheme));
        let ports = ports
            .iter()
            .filter(|port| previous.is_some_and(|p| p.contains(*port)) == shared)
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        if ports.is_empty() {
            continue;
        }
        let host = host.unwrap_or(loc.pick("能连任何公网网站", "Any public site"));
        let ports = ports.join(", ");
        lines.push(match loc {
            UiLocale::ZhHans => format!("{host} · {scheme} · 端口 {ports}"),
            UiLocale::En => format!("{host} · {scheme} · ports {ports}"),
        });
    }
    lines
}

fn network_row(
    loc: UiLocale,
    caps: &[Capability],
    mut details: Vec<String>,
    hint: Option<&str>,
) -> Row {
    let protocols = caps
        .iter()
        .map(|&cap| label(loc, cap))
        .collect::<Vec<_>>()
        .join(", ");
    let mut title = loc.pick("联网", "Connect to the network").to_owned();
    if !protocols.is_empty() {
        title.push_str(&format!(" · {protocols}"));
    }
    if let Some(hint) = hint {
        details.push(hint.to_owned());
    }
    Row {
        label: title,
        details,
    }
}

fn same_subtitle_scope(a: &SubtitleTransferSpec, b: &SubtitleTransferSpec) -> bool {
    a.mode == b.mode
        && a.disclosure == b.disclosure
        && a.max_payload_bytes
            .unwrap_or(SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES)
            == b.max_payload_bytes
                .unwrap_or(SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES)
        && a.endpoints.iter().collect::<BTreeSet<_>>() == b.endpoints.iter().collect()
}

fn subtitle_lines(loc: UiLocale, spec: &SubtitleTransferSpec) -> Vec<String> {
    let mut lines = vec![match spec.mode {
        SubtitleTransferMode::LocalOnly => loc
            .pick("只在本机翻译", "Translated on this device")
            .to_owned(),
        SubtitleTransferMode::HostMediated => loc
            .pick(
                "由 Iris 发送到所选服务",
                "Iris sends text to the selected service",
            )
            .to_owned(),
    }];
    lines.extend(spec.endpoints.iter().cloned());
    let limit = spec
        .max_payload_bytes
        .unwrap_or(SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES);
    lines.push(match loc {
        UiLocale::ZhHans => format!("每次最多 {limit} 字节"),
        UiLocale::En => format!("Up to {limit} bytes per transfer"),
    });
    if let Some(note) = &spec.disclosure {
        lines.push(format!(
            "{} · {note}",
            loc.pick("插件说明", "Plugin disclosure")
        ));
    }
    lines
}

fn speech(manifest: &Manifest) -> BTreeSet<(&str, &str)> {
    manifest
        .dock_panels
        .iter()
        .filter_map(|p| p.speech.as_ref())
        .map(|service| (service.endpoint.as_str(), service.model.as_str()))
        .collect()
}

fn groups(loc: UiLocale, caps: &BTreeSet<Capability>, manifest: Option<&Manifest>) -> Vec<Row> {
    let mut rows = Vec::new();
    for group in [
        &[ControlPlayback][..],
        &[Annotations],
        &[ReadState, ReadChapters],
        &[MediaSource, UrlResolver],
        &[MediaEnhance],
        &[InsertVideoFrame, ReadSubtitleCue],
        &[Notifications],
        SURFACES,
        &[UiTheme],
    ] {
        let members = group
            .iter()
            .copied()
            .filter(|cap| caps.contains(cap))
            .collect::<Vec<_>>();
        if members.is_empty() {
            continue;
        }
        let names = members
            .iter()
            .map(|&cap| label(loc, cap))
            .collect::<Vec<_>>()
            .join(loc.pick("、", ", "));
        let title = if SURFACES.contains(&group[0]) {
            match loc {
                UiLocale::ZhHans => format!("在{names}显示内容"),
                UiLocale::En => format!("Show content in the {names}"),
            }
        } else if members.as_slice() == [InsertVideoFrame, ReadSubtitleCue] {
            loc.pick(
                "点击时把画面或字幕放进笔记",
                "Insert frames or subtitles into notes when you click",
            )
            .to_owned()
        } else {
            names
        };
        let mut details = Vec::new();
        if let Some(m) = manifest {
            if members.contains(&UrlResolver) {
                details.extend(m.url_patterns.iter().cloned());
            }
            if members.contains(&UiDockPanel) {
                details.extend(m.dock_panels.iter().map(|p| p.title.clone()));
            }
        }
        rows.push(Row {
            label: title,
            details,
        });
    }
    rows
}

impl Permissions {
    fn add_files(&mut self, loc: UiLocale, current: &[String], previous: &[String]) {
        let files = current.iter().collect::<BTreeSet<_>>();
        let old = previous.iter().collect::<BTreeSet<_>>();
        for (details, target) in [
            (
                files.difference(&old).copied().cloned().collect::<Vec<_>>(),
                &mut self.attention,
            ),
            (
                files.intersection(&old).copied().cloned().collect(),
                &mut self.existing,
            ),
            (
                old.difference(&files).copied().cloned().collect(),
                &mut self.removed,
            ),
        ] {
            if !details.is_empty() {
                target.push(Row {
                    label: label(loc, ReadLocalFiles).into(),
                    details,
                });
            }
        }
    }

    pub(super) fn for_package(
        loc: UiLocale,
        m: &Manifest,
        previous: Option<&Installed>,
        prior_manifest: Option<&Manifest>,
    ) -> Self {
        let current = m.permissions.iter().copied().collect::<BTreeSet<_>>();
        let prior = previous.filter(|p| p.plugin_id == m.id);
        let empty = BTreeSet::new();
        let grants = prior.map_or(&empty, |p| &p.grants);
        let mut rows = Self::default();
        let mut added = current.difference(grants).copied().collect::<BTreeSet<_>>();
        let mut kept = current
            .intersection(grants)
            .copied()
            .collect::<BTreeSet<_>>();
        let removed = grants
            .difference(&current)
            .copied()
            .collect::<BTreeSet<_>>();

        let now = destinations(&m.network, &current);
        let old = prior
            .map(|p| destinations(&p.network, grants))
            .unwrap_or_default();
        // A delta can be empty even when the complete grant lists static hosts.
        let network_hint = if now.is_empty() {
            loc.pick(
                "连接具体服务需要单独授权。",
                "Connections require separate service approval.",
            )
        } else {
            loc.pick(
                "也能连接单独允许的服务。内网设备须逐个授权。",
                "Separately approved services are also allowed. Local devices require individual approval.",
            )
        };
        for (caps, lines, target, hint) in [
            (
                &added,
                network_lines(loc, &now, &old, false),
                &mut rows.attention,
                Some(network_hint),
            ),
            (
                &kept,
                network_lines(loc, &now, &old, true),
                &mut rows.existing,
                Some(network_hint),
            ),
            (
                &removed,
                network_lines(loc, &old, &now, false),
                &mut rows.removed,
                None,
            ),
        ] {
            let protocols = NETWORK
                .iter()
                .copied()
                .filter(|c| caps.contains(c))
                .collect::<Vec<_>>();
            if !protocols.is_empty() || !lines.is_empty() {
                target.push(network_row(loc, &protocols, lines, hint));
            }
        }

        let old_files = prior
            .filter(|_| grants.contains(&ReadLocalFiles))
            .map_or(&[][..], |p| p.local_files.as_slice());
        rows.add_files(loc, &m.local_files, old_files);

        for cap in [
            ReadMediaAudio,
            UiTextChanges,
            Secrets,
            UploadSelection,
            TranscribeAudio,
            SubtitleTranslate,
        ] {
            if removed.contains(&cap) {
                rows.removed.push(Row {
                    label: label(loc, cap).into(),
                    details: vec![],
                });
            }
            if !current.contains(&cap) {
                continue;
            }
            let mut details = Vec::new();
            let mut changed = false;
            match cap {
                ReadMediaAudio if current.iter().any(|c| NETWORK.contains(c)) => {
                    // Adding the first network grant changes what can be done with existing audio access.
                    changed = !NETWORK.iter().any(|c| grants.contains(c));
                    details.push(
                        loc.pick(
                            "它也能把声音发到获准连接的地址。",
                            "It can also send audio to approved destinations.",
                        )
                        .into(),
                    );
                }
                TranscribeAudio => {
                    let services = speech(m);
                    changed = prior_manifest.is_none_or(|p| speech(p) != services);
                    details.extend(
                        services
                            .into_iter()
                            .map(|(endpoint, model)| format!("{endpoint} · {model}")),
                    );
                }
                SubtitleTranslate => {
                    if let Some(spec) = &m.subtitle_transfer {
                        changed = prior
                            .and_then(|p| p.subtitle_transfer.as_ref())
                            .is_none_or(|old| !same_subtitle_scope(old, spec));
                        details = subtitle_lines(loc, spec);
                    }
                }
                _ => {}
            }
            let target = if added.contains(&cap) || changed {
                &mut rows.attention
            } else {
                &mut rows.existing
            };
            target.push(Row {
                label: label(loc, cap).into(),
                details,
            });
        }
        if kept.contains(&UrlResolver)
            && prior_manifest.is_none_or(|p| {
                p.url_patterns.iter().collect::<BTreeSet<_>>() != m.url_patterns.iter().collect()
            })
        {
            kept.remove(&UrlResolver);
            added.insert(UrlResolver);
        }
        rows.other = groups(loc, &added, Some(m));
        rows.existing.extend(groups(loc, &kept, Some(m)));
        rows.removed.extend(groups(loc, &removed, None));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::v2::HostRule;

    fn rule(host: &str, schemes: &[&str], ports: &[u16]) -> HostRule {
        HostRule {
            host: host.into(),
            schemes: schemes.iter().map(|s| s.to_string()).collect(),
            ports: ports.to_vec(),
        }
    }

    #[test]
    fn network_scope_follows_transport_rules_and_includes_implicit_public_ports() {
        let network = NetworkDeclaration {
            net_public: true,
            public_ports: vec![443, 8443],
            net_hosts: vec![rule("*.example.com", &["https", "wss"], &[9000])],
            tcp_targets: vec![rule("db.example.com", &["tls"], &[5432])],
        };
        let tcp = destinations(&network, &BTreeSet::from([NetTcp]));
        assert_eq!(tcp.len(), 1);
        assert_eq!(
            tcp[&(Some("db.example.com"), "tls")],
            BTreeSet::from([5432])
        );
        let web = destinations(&network, &BTreeSet::from([NetHttp]));
        assert_eq!(web.len(), 3);
        assert_eq!(web[&(None, "http")], BTreeSet::from([80, 443, 8443]));
        assert_eq!(web[&(None, "https")], web[&(None, "http")]);
        assert_eq!(
            web[&(Some("*.example.com"), "https")],
            BTreeSet::from([9000])
        );
        let ws = destinations(&network, &BTreeSet::from([NetWs]));
        assert!(ws.contains_key(&(Some("*.example.com"), "wss")));
        assert!(!ws.contains_key(&(None, "https")));
    }

    #[test]
    fn same_capability_shows_only_new_sites_protocols_and_ports_up_front() {
        let mut network = NetworkDeclaration {
            net_hosts: vec![rule("example.com", &["https"], &[443, 8443])],
            ..Default::default()
        };
        let old = network.clone();
        let caps = BTreeSet::from([NetHttp]);
        let before = destinations(&old, &caps);
        network.net_hosts = vec![
            rule("example.com", &["https"], &[8443]),
            rule("example.com", &["https"], &[443]),
        ];
        assert_eq!(destinations(&network, &caps), before);
        network
            .net_hosts
            .push(rule("example.com", &["https"], &[443, 9443]));
        network
            .net_hosts
            .push(rule("example.com", &["http"], &[80]));
        network
            .net_hosts
            .push(rule("api.example.com", &["https"], &[443]));
        let after = destinations(&network, &caps);
        let added = network_lines(UiLocale::En, &after, &before, false);
        assert_eq!(added.len(), 3);
        assert!(added.contains(&"example.com · https · ports 9443".to_owned()));
        assert!(added.contains(&"example.com · http · ports 80".to_owned()));
        assert!(added.contains(&"api.example.com · https · ports 443".to_owned()));
        assert_eq!(
            network_lines(UiLocale::En, &after, &before, true),
            ["example.com · https · ports 443, 8443"]
        );
        assert!(network_lines(UiLocale::En, &before, &after, false).is_empty());
    }

    #[test]
    fn changed_paths_are_never_folded_into_the_existing_file_grant() {
        let mut rows = Permissions::default();
        rows.add_files(
            UiLocale::ZhHans,
            &["~/two".into(), "~/one".into()],
            &["~/one".into(), "~/old".into()],
        );
        assert_eq!(rows.attention[0].details, ["~/two"]);
        assert_eq!(rows.existing[0].details, ["~/one"]);
        assert_eq!(rows.removed[0].details, ["~/old"]);
    }

    #[test]
    fn grouped_labels_do_not_claim_unrequested_actions() {
        let rows = groups(
            UiLocale::ZhHans,
            &BTreeSet::from([ReadChapters, UiSidebar, UiToolbar, ReadSubtitleCue]),
            None,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].label, "读取章节标记");
        assert!(!rows[1].label.contains("画面"));
        assert_eq!(rows[2].label, "在侧栏、控制栏显示内容");
    }

    #[test]
    fn subtitle_scope_includes_route_limit_and_disclosure() {
        let spec = SubtitleTransferSpec {
            mode: SubtitleTransferMode::HostMediated,
            endpoints: vec!["https://example.com/translate".into()],
            max_payload_bytes: Some(4096),
            disclosure: Some("Test service".into()),
        };
        let lines = subtitle_lines(UiLocale::En, &spec);
        assert_eq!(lines[1], spec.endpoints[0]);
        assert!(lines[2].contains("4096"));
        assert!(lines[3].contains("Test service"));
        let mut prior = spec.clone();
        prior.endpoints.push("https://example.com/other".into());
        assert!(!same_subtitle_scope(&prior, &spec));
        let mut reordered = prior.clone();
        reordered.endpoints.reverse();
        assert!(same_subtitle_scope(&prior, &reordered));
        reordered.disclosure = None;
        assert!(!same_subtitle_scope(&prior, &reordered));
    }
}
