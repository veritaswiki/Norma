use norma_core::{AtomKind, AtomValue, Cardinality, GuardPolarity, ScopeKey, WitnessKind};
use norma_store::NormaStore;
use norma_store::bulk::{BulkAtomInput, BulkIngestItem, DEFAULT_BULK_CHUNK_SIZE};
use norma_store::importers::distill::{
    DocKind, DocLifecycle, DocumentInput, SessionInput, SessionTurn, distill_document,
    distill_session,
};

use crate::harness::DeterministicRng;

pub(super) fn seed_bilingual_real_shaped_fixture(
    store: &NormaStore,
    rng: &mut DeterministicRng,
) -> Result<(), String> {
    let mut items: Vec<BulkIngestItem> = Vec::with_capacity(2_500);

    let core_guards: &[(&str, GuardPolarity, &str, Option<&str>, bool)] = &[
        (
            "lab:rust",
            GuardPolarity::Forbid,
            "unsafe_code is forbidden in the instrument simulator",
            Some("use safe Rust for all conversions"),
            true,
        ),
        (
            "lab:modes",
            GuardPolarity::Require,
            "store measurements in 0700 directories and 0600 files",
            None,
            true,
        ),
        (
            "lab:calibration",
            GuardPolarity::Forbid,
            "校准期间禁止旋转波段选择器",
            Some("先暂停观测并锁定滤镜位置"),
            true,
        ),
        (
            "lab:reference",
            GuardPolarity::Forbid,
            "禁止覆盖光谱基准文件",
            Some("将本次读数写入带批次号的新文件"),
            true,
        ),
        (
            "lab:transport",
            GuardPolarity::Forbid,
            "观测仪与星图服务不可同时占用本机接收端口",
            Some("模拟器使用回环端口 127.0.0.1:24119"),
            true,
        ),
    ];
    for (target, polarity, rule, redirect, hard_pin) in core_guards {
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::Guard {
                target: (*target).to_string(),
                polarity: *polarity,
                rule: (*rule).to_string(),
                redirect: redirect.map(ToString::to_string),
                hard_pin: *hard_pin,
            },
            WitnessKind::PrincipalDirective,
        );
        a.actor_harness = "importer:demo_store".to_string();
        a.evidence_ref = format!("store:rule:{target}");
        items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    let infra_facts: &[(&str, &str, &str)] = &[
        (
            "svc:dome",
            "bind_addr",
            "Dome控制器接收本地指令 127.0.0.1:24119 同步观测窗口",
        ),
        (
            "svc:focus",
            "endpoint",
            "自动调焦仪 FocusRing 在 127.0.0.1:24861 记录步数",
        ),
        (
            "svc:prism",
            "endpoint",
            "Prism色散曲线查询端口 127.0.0.1:24862",
        ),
        (
            "svc:mount",
            "endpoint",
            "方位引擎跟踪赤道仪指针 127.0.0.1:24863",
        ),
        (
            "svc:radio",
            "endpoint",
            "无线电测试台 127.0.0.1:24864 回放频谱",
        ),
        (
            "net:east",
            "relay",
            "东台站节点 node-iris.test 192.0.2.81:24411 每分钟回传背景温度",
        ),
        (
            "net:west",
            "relay",
            "西台站节点 node-iris-2.test 198.51.100.81:24412 周期测量风力",
        ),
        (
            "host:telescope",
            "role",
            "海镜台节点 node-brine.test 聚合分光观测原始记录",
        ),
        (
            "host:scanner",
            "role",
            "node-scan.test 负责胶片扫描与批量曝光整理",
        ),
        (
            "code:azimuth",
            "path",
            "/srv/observatory/axis/src/azimuth.rs 按标定偏移换算角度",
        ),
        (
            "code:offset",
            "path",
            "/srv/observatory/axis/src/offset.rs 根据星图选择近邻参照物",
        ),
        (
            "code:replay",
            "crate",
            "norma-eval 验证重复写入同批次后的可见结果",
        ),
        (
            "code:compiler",
            "crate",
            "norma-core 在字段提取时检查 unwrap_used 约束",
        ),
        (
            "code:storage",
            "crate",
            "norma-store 保存校准条目及其替换关系",
        ),
        (
            "code:transport",
            "crate",
            "norma-server 为望远镜实验提供本机查询接口",
        ),
        (
            "code:cli",
            "crate",
            "norma-cli 读取最近的校准参数和对应证据",
        ),
        (
            "guide:tracking",
            "summary",
            "更换相机后重新标定导星镜并检查极轴",
        ),
        (
            "guide:recording",
            "summary",
            "低温实验结束后先导出光谱数据再停止温控",
        ),
        (
            "sensor:sky",
            "sampling",
            "Cove 7 Iris (cove-7-iris) 负责短曝光和批量校准",
        ),
        (
            "sensor:night",
            "sampling",
            "Cove 7 Flint 用于长曝光与弱光成像",
        ),
        ("sensor:deep", "sampling", "Reef Max 3.2 定时获取校正用暗帧"),
        ("sensor:wind", "stream", "Vela 计算风速变化并发出转台警报"),
        ("ui:star", "runtime", "StarGrid显示导航星轨迹与天空坐标"),
        (
            "infra:brine",
            "topology",
            "海镜台 brinelab 采用双镜筒与独立传感器时钟",
        ),
    ];

    for (i, (subj, slot, val)) in infra_facts.iter().enumerate() {
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: (*subj).to_string(),
                slot: (*slot).to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal((*val).to_string()),
            },
            WitnessKind::ToolReceipt,
        );
        a.actor_harness = "importer:demo_store".to_string();
        a.evidence_ref = format!("store:fact:{i:03}");
        items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    let alias_defs: &[(&str, &str)] = &[
        ("alias:ir", "IR / 虹镜头 = Cove 7 Iris"),
        ("alias:ir_id", "虹镜头 = cove-7-iris"),
        ("alias:flt", "FLT = Cove 7 Flint"),
        ("alias:vela", "VE LA / Vella = Vela"),
        ("alias:reef", "R MAX 3.2 = Reef Max 3.2"),
        ("alias:grid", "星图仪 = StarGrid"),
        ("alias:brine", "海镜台 = brinelab"),
    ];
    for (subj, val) in alias_defs {
        let mut a = BulkAtomInput::new(
            "infra-lab",
            ScopeKey::global(),
            AtomKind::State {
                subject: (*subj).to_string(),
                slot: "canonical".to_string(),
                cardinality: Cardinality::Set,
                value: AtomValue::Literal((*val).to_string()),
            },
            WitnessKind::ToolReceipt,
        );
        a.actor_harness = "importer:demo_store".to_string();
        a.evidence_ref = format!("store:alias:{subj}");
        items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    let cross_space_docs: &[(&str, &str, DocKind, &str, &str)] = &[
        (
            "team-doc",
            "ferry",
            DocKind::Memory,
            "渡轮图册索引",
            "渡轮航时记录站 192.0.2.43:26116 的清册由 /srv/ferry/src/index.rs 生成，包含潮汐标签与港口坐标。",
        ),
        (
            "team-doc",
            "lights",
            DocKind::Experience,
            "灯塔年表核对",
            "读取 192.0.2.44:26117 的灯塔值班表，比对夜间观测时刻，禁止跨空间追加修订。",
        ),
        (
            "team-doc",
            "harbor",
            DocKind::Memory,
            "船坞维护表",
            "检查 /srv/harbor/catalog/berths.ts 和 192.0.2.45:26118 的泊位索引是否与航道图一致。",
        ),
        (
            "sim",
            "tide",
            DocKind::Memory,
            "潮流模拟器",
            "启动潮汐回放时加载 /opt/tide/sim/wharf.ini，读取 198.51.100.23:11238 的水位刻度。",
        ),
        (
            "sim",
            "drift",
            DocKind::Experience,
            "浮标漂移验算",
            "根据相邻水道的潮差运行 /opt/tide/tools/check_drift.py，核对浮标经纬度与速度上限。",
        ),
        (
            "default",
            "protocol",
            DocKind::Wiki,
            "观测报告协议",
            "报告使用 NORM/1 分隔固定条件和临时观测值。每次换镜后记录新基准及其来源以供复查。",
        ),
        (
            "default",
            "search",
            DocKind::Memory,
            "多语索引说明",
            "同一条目含有中文仪器名称和英文序号，搜索时保留连字符并检查相邻汉字组成的索引项。",
        ),
    ];
    for (sp, id, kind, title, content) in cross_space_docs {
        if let Some(item) = distill_document(DocumentInput {
            source_family: "demo_store".to_string(),
            doc_kind: *kind,
            source_id: (*id).to_string(),
            space_id: Some((*sp).to_string()),
            scope: ScopeKey::global(),
            title: (*title).to_string(),
            content: (*content).to_string(),
            tags: vec![(*sp).to_string(), (*id).to_string()],
            created_at_ms: Some(1_733_000_000_000),
            lifecycle: DocLifecycle::Active,
            witness_override: None,
            max_blob_bytes: 64 * 1024,
        }) {
            items.push(item);
        }
    }

    for i in 0..85usize {
        let port = 20_000 + i;
        let ip = format!("198.18.{}.{}", 1 + (i / 50), 10 + (i % 50));
        let path = format!("/srv/observatory/infra-lab/playbooks/runbook_{i:03}.sh");
        let doc = DocumentInput {
            source_family: "playbook".to_string(),
            doc_kind: if i % 2 == 0 {
                DocKind::Skill
            } else {
                DocKind::Experience
            },
            source_id: format!("sky_rule_{i:03}"),
            space_id: Some("infra-lab".to_string()),
            scope: ScopeKey {
                workspace: Some(format!("ws-ops-{}", i % 4)),
                repo: None,
                task: None,
                session: None,
            },
            title: format!("观测规程_{i:03} sky_trace_{i:03}"),
            content: format!(
                "仪器标定 #{i:03}：发现 {ip}:{port} 出现光轴误差时，读取 {path} 并比较两台光谱仪的暗场曲线。"
            ),
            tags: vec![format!("sky_trigger_{i:03}"), "ops_playbook".to_string()],
            created_at_ms: Some(1_733_100_000_000 + (i as i64) * 1_000),
            lifecycle: DocLifecycle::Active,
            witness_override: None,
            max_blob_bytes: 64 * 1024,
        };
        if let Some(item) = distill_document(doc) {
            items.push(item);
        }
    }

    let families = [
        "t3_code",
        "antigravity_acp",
        "codex",
        "claude_code",
        "pi_coding_agent",
    ];
    let spaces = ["infra-lab", "default", "team-doc", "sim"];
    for s in 0..60usize {
        let fam = families[s % families.len()];
        let sp = spaces[s % spaces.len()];
        let port = 21_000 + s;
        let host = format!("node-{sp}-{s:02}.test");
        let file = format!("/srv/observatory/{sp}/src/mod_{s:02}.rs");
        let sess = SessionInput {
            agent_family: fam.to_string(),
            session_id: format!("hist_{fam}_{s:04}_{}", rng.hex(6)),
            space_id: Some(sp.to_string()),
            workspace: Some(format!("/srv/observatory/{sp}")),
            title: format!("复查 {host} 端口 {port} 调焦记录 #{s:02}"),
            created_at_ms: Some(1_733_200_000_000 + (s as i64) * 5_000),
            turns: vec![
                SessionTurn {
                    role: "user".to_string(),
                    text: format!("如何比较 {host}:{port} 的时钟漂移和 {file} 定义的测量基准？"),
                    tool_name: None,
                },
                SessionTurn {
                    role: "assistant".to_string(),
                    text: format!(
                        "Fixed: compared calibration samples from {host}:{port} against the reference frame in {file} using sidereal time."
                    ),
                    tool_name: Some("run_command".to_string()),
                },
            ],
            exclude_from_distillation: false,
            max_blob_bytes: 64 * 1024,
        };
        if let Some(item) = distill_session(sess) {
            items.push(item);
        }
    }

    let cjk_domains = [
        "极轴误差估算",
        "气象测量校正",
        "望远镜筒装配",
        "折射系数换算",
        "港口照明记录",
        "滤色镜片保养",
        "高空风速测定",
        "方位转台维护",
        "航标水位跟踪",
        "曝光底片归档",
    ];
    let cjk_verbs = [
        "测量间距",
        "读数比对",
        "冷却曲线",
        "仪器标定",
        "样本归类",
        "时钟校准",
        "焦距复测",
        "逆向回放",
    ];
    let en_modules = [
        "exposure_control",
        "sidereal_clock",
        "lens_alignment",
        "vane_sensor",
        "altitude_gauge",
        "harbor_beacon",
        "sample_catalog",
        "orbit_tracker",
        "dome_position",
        "focus_monitor",
    ];
    for idx in 0..1_200usize {
        let sp = spaces[idx % spaces.len()];
        let cjk = cjk_domains[idx % cjk_domains.len()];
        let verb = cjk_verbs[(idx / cjk_domains.len()) % cjk_verbs.len()];
        let en = en_modules[(idx / spaces.len()) % en_modules.len()];
        let ip = format!("198.{}.{}.{}", 18 + idx % 2, 1 + idx / 200, 10 + idx % 200);
        let port = 22_000 + idx;
        let path = format!("/srv/{sp}/cluster_{:02}/{en}/mod_{idx:04}.rs", idx % 32);
        let mut a = BulkAtomInput::new(
            sp,
            ScopeKey {
                workspace: Some(format!("ws-{}", idx % 4)),
                repo: Some(format!("repo-{}", idx % 8)),
                task: None,
                session: None,
            },
            AtomKind::State {
                subject: format!("cfg:{en}:{idx:04}"),
                slot: "spec".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("{cjk} {verb}_{idx:04} {ip}:{port} {path}")),
            },
            WitnessKind::ToolReceipt,
        );
        a.actor_harness = "importer:demo_store".to_string();
        a.evidence_ref = format!("store:bg:{idx:04}");
        items.push(BulkIngestItem::Atom(Box::new(a)));
    }

    store
        .ingest_batch_chunked(items, DEFAULT_BULK_CHUNK_SIZE)
        .map_err(|e| format!("seed bilingual fixture ingest_batch_chunked: {e}"))?;

    Ok(())
}
