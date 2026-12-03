//! GameEngine host managing World state, SimulationRunner, SQLite WAL persistence,
//! NPC evolutionary replenishment, and WebSocket tick event broadcasts.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use meridian_core::{
    from_money, snapshot::StarSystemView, Intent, ProductionCatalog, RejectedIntent, ShipSize,
    TickReport, World, WorldSnapshot,
};
use meridian_sandbox::{
    NpcGenome, PlayerRunConfig, PlayerRunOutput, PlayerScriptBundle, SimulationRunner,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};

use crate::storage::SqliteStore;
use crate::telemetry::{EconomySample, TelemetryTracker, TickPhases};

pub const STARTER_PLAYER_JS: &str = r#"// 《Meridian》策略脚本入口（API v2）
// 保存并热重载后，每个 tick 自动调用一次 module.exports.loop()

module.exports.loop = function () {
  // 在这里编写你的生产、运输与交易策略
};
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaderboardRow {
    pub id: String,
    pub name: String,
    pub is_player: bool,
    pub home_planet_id: String,
    pub net_liquid: f64,
    pub plots_count: usize,
    pub buildings_count: usize,
    pub open_orders_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanetSummary {
    pub id: String,
    #[serde(default)]
    pub system_id: String,
    pub name: String,
    pub archetype: String,
    pub wealth_tier: u8,
    pub prosperity: f64,
    pub population: f64,
    pub treasury: f64,
    pub bank_reserves: f64,
    pub bank_rate_bps: u32,
    pub waste_backlog: u32,
    pub unclaimed_plots: u32,
    pub orbit_radius: f64,
    pub orbit_angle: f64,
    #[serde(default)]
    pub habitability: f64,
    #[serde(default)]
    pub solar_mult: f64,
    #[serde(default)]
    pub mineral_mult: f64,
    #[serde(default)]
    pub water_mult: f64,
    #[serde(default)]
    pub ocean_ratio: f64,
    #[serde(default)]
    pub rotation_days: f64,
    #[serde(default)]
    pub visual_seed: u32,
    #[serde(default)]
    pub city_count: u32,
    #[serde(default)]
    pub city_level: u32,
    #[serde(default)]
    pub city_capacity: f64,
    pub demands: HashMap<String, u32>,
    #[serde(default)]
    pub last_bought: HashMap<String, u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketTickerRow {
    pub station_id: String,
    pub item_id: String,
    pub best_bid: Option<f64>,
    pub best_ask: Option<f64>,
    pub last_price: f64,
    pub vol_50t: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisibleFlight {
    /// Opaque boot-salted animation key (never leaks foreign `ship_id` or `owner_id`).
    pub key: u64,
    pub is_mine: bool,
    /// Only populated (`Some(ship_id)`) for the viewer's own ships.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ship_id: Option<u64>,
    pub size: ShipSize,
    pub from: String,
    pub to: String,
    pub launch_tick: u64,
    pub arrival_tick: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateResponse {
    pub tick: u64,
    pub cpi: f64,
    pub paused: bool,
    pub tick_ms: u64,
    pub headless_fast: bool,
    pub conservation_error: i128,
    pub total_minted: f64,
    pub hub_orbit_radius: f64,
    pub hub_orbit_days: f64,
    pub hub_orbit_angle: f64,
    #[serde(default)]
    pub systems: Vec<StarSystemView>,
    pub planets: Vec<PlanetSummary>,
    pub leaderboard: Vec<LeaderboardRow>,
    pub market_tickers: Vec<MarketTickerRow>,
    pub player_snapshot: Option<WorldSnapshot>,
    pub last_player_output: Option<PlayerRunOutput>,
    #[serde(default)]
    pub last_rejected: Vec<RejectedIntent>,
    #[serde(default)]
    pub visible_flights: Vec<VisibleFlight>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickBroadcast {
    pub kind: &'static str,
    pub tick: u64,
    pub cpi: f64,
    pub paused: bool,
    pub tick_ms: u64,
    pub headless_fast: bool,
    pub fills_count: usize,
    pub bankruptcies: Vec<String>,
    pub rejected_intents: usize,
    pub conservation_error: i128,
    pub hub_orbit_radius: f64,
    pub hub_orbit_days: f64,
    pub hub_orbit_angle: f64,
    pub planets: Vec<PlanetSummary>,
    pub leaderboard: Vec<LeaderboardRow>,
    pub player_outputs: HashMap<String, PlayerRunOutput>,
    #[serde(default)]
    pub company_rejections: HashMap<String, Vec<RejectedIntent>>,
}

fn env_npc_count(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.min(500))
        .unwrap_or(default)
}

pub struct GameEngine {
    pub world: World,
    pub runner: SimulationRunner,
    pub store: SqliteStore,
    pub data_path: PathBuf,
    pub paused: bool,
    pub tick_ms: u64,
    pub headless_fast: bool,
    init_npcs: usize,
    max_npcs: usize,
    next_npc_seq: u64,
    saved_player_memories: HashMap<String, (String, bool)>,
    world_dirty: bool,
    pending_fills: Vec<meridian_core::TradeFill>,
    pending_bankruptcies: Vec<String>,
    pending_new_npcs: Vec<(String, NpcGenome)>,
    pending_persist_ticks: u64,
    pub events_tx: broadcast::Sender<TickBroadcast>,
    /// 注册/登录限流器（内存态，进程内单例）
    pub auth: crate::auth::AuthLimiter,
    /// 服务端运行时遥测与经济趋势采样
    pub telemetry: TelemetryTracker,
    /// Per-company sliding 50-tick history of `(tick, net_liquid, estimated_assets)` for admin growth metrics.
    company_asset_history: HashMap<String, VecDeque<(u64, f64, f64)>>,
}

impl Drop for GameEngine {
    fn drop(&mut self) {
        let _ = self.flush_persistence();
    }
}

/// 手动指令队列每公司上限：防止连接方无限堆叠意图把内存打爆。
pub const MAX_MANUAL_INTENTS_PER_COMPANY: usize = 256;

/// queue_manual_intent 的失败原因；api 层据此映射 404 / 429。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentQueueError {
    UnknownCompany(String),
    QueueFull { company_id: String, limit: usize },
}

impl std::fmt::Display for IntentQueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownCompany(id) => write!(f, "Unknown company '{id}'"),
            Self::QueueFull { company_id, limit } => write!(
                f,
                "手动指令队列已满：公司 '{company_id}' 上限 {limit} 条，请稍后重试"
            ),
        }
    }
}

impl std::error::Error for IntentQueueError {}

impl GameEngine {
    pub fn bootstrap(
        data_path: PathBuf,
        mut store: SqliteStore,
        tick_ms: u64,
    ) -> Result<Self, String> {
        let catalog = ProductionCatalog::load_from_file(&data_path)?;
        let mut runner = SimulationRunner::new(PlayerRunConfig::from_env());

        let (events_tx, _) = broadcast::channel(64);

        let max_npcs = env_npc_count("MERIDIAN_MAX_NPCS", 10_000);
        let init_npcs = env_npc_count("MERIDIAN_INIT_NPCS", 48).min(max_npcs.max(48));

        if let Some(mut restored_world) = store.load_world()? {
            restored_world.catalog = catalog;
            let migrated_instant = restored_world.migrate_instant_station_inventory();
            if migrated_instant > 0 {
                tracing::info!(
                    migrated_instant,
                    "已将历史滞留轨道站的瞬时物品（电力/排污凭证）无损归还星球地面库存"
                );
            }
            let migrated_civic = restored_world.migrate_civic_economy();
            if migrated_civic > 0 {
                tracing::info!(
                    migrated_civic,
                    "已将历史存档行星的市政产出系数同步升级至 20x 需求规模"
                );
            }
            let bundles = store.load_all_player_bundles()?;
            let memories = store.load_all_player_memories()?;
            let genomes = store.load_all_npc_genomes()?;
            let mut npc_memories = store.load_all_npc_memories()?;

            for (cid, bundle) in bundles {
                runner.set_player_script(cid, bundle);
            }
            let saved_player_memories = memories.clone();
            for (cid, (mem, enabled)) in memories {
                let entry = runner.players.entry(cid).or_default();
                entry.memory_json = mem;
                entry.enabled = enabled;
            }
            for (cid, genome) in genomes {
                let mem = npc_memories.remove(&cid).unwrap_or_default();
                runner.register_npc_with_memory(cid, genome, mem);
            }

            // Ensure default player has a script if spawned without one
            for (cid, comp) in &restored_world.companies {
                if comp.is_player && !runner.players.contains_key(cid) {
                    runner.set_player_script(
                        cid,
                        PlayerScriptBundle::single_main(STARTER_PLAYER_JS),
                    );
                }
            }

            let max_existing_seq = restored_world
                .companies
                .keys()
                .filter_map(|id| id.strip_prefix("npc_evo_")?.parse::<u64>().ok())
                .max()
                .unwrap_or(99);
            let next_npc_seq = (max_existing_seq + 1).max(100);
            let mut engine = Self {
                world: restored_world,
                runner,
                store,
                data_path,
                paused: false,
                tick_ms,
                headless_fast: false,
                init_npcs,
                max_npcs,
                next_npc_seq,
                saved_player_memories,
                world_dirty: false,
                pending_fills: Vec::new(),
                pending_bankruptcies: Vec::new(),
                pending_new_npcs: Vec::new(),
                pending_persist_ticks: 0,
                events_tx,
                auth: crate::auth::AuthLimiter::default(),
                telemetry: TelemetryTracker::default(),
                company_asset_history: HashMap::new(),
            };
            // Heal cohort if an older DB has fewer than the minimum active NPC floor (respecting 90% plot cap)
            let floor = 36.min(engine.max_npcs);
            while engine.world.companies.values().filter(|c| !c.is_player).count() < floor {
                let before = engine.world.companies.len();
                engine.respawn_evolved_npc();
                if engine.world.companies.len() == before {
                    break;
                }
            }
            return Ok(engine);
        }

        let mut world = World::new_generated(catalog, generate_world_seed());
        Self::seed_initial_actors(&mut world, &mut runner, &mut store, init_npcs)?;
        store.save_world(&world)?;

        let mut saved_player_memories = HashMap::new();
        saved_player_memories.insert("player1".to_string(), ("{}".to_string(), true));

        Ok(Self {
            world,
            runner,
            store,
            data_path,
            paused: false,
            tick_ms,
            headless_fast: false,
            init_npcs,
            max_npcs,
            next_npc_seq: 100,
            saved_player_memories,
            world_dirty: false,
            pending_fills: Vec::new(),
            pending_bankruptcies: Vec::new(),
            pending_new_npcs: Vec::new(),
            pending_persist_ticks: 0,
            events_tx,
            auth: crate::auth::AuthLimiter::default(),
            telemetry: TelemetryTracker::default(),
            company_asset_history: HashMap::new(),
        })
    }

    fn preferred_player_home_planet(world: &World) -> String {
        let mut candidates: Vec<&meridian_core::Planet> = world.planets.values().collect();
        candidates.sort_by(|a, b| {
            let a_avail = (a.unclaimed_plots_remaining > 0) as u8;
            let b_avail = (b.unclaimed_plots_remaining > 0) as u8;
            b_avail
                .cmp(&a_avail)
                .then_with(|| {
                    let ascore = a.mineral_mult * 0.55 + a.habitability * 0.45;
                    let bscore = b.mineral_mult * 0.55 + b.habitability * 0.45;
                    bscore
                        .partial_cmp(&ascore)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        candidates
            .first()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| "P1".to_string())
    }

    fn allocate_initial_npcs(world: &World, target_total: usize) -> Vec<(&'static str, String)> {
        let mut planets: Vec<&meridian_core::Planet> = world.planets.values().collect();
        planets.sort_by(|a, b| a.id.cmp(&b.id));
        if planets.is_empty() || target_total == 0 {
            return Vec::new();
        }

        let weights: Vec<f64> = planets
            .iter()
            .map(|p| {
                1.0 + (p.city_count as f64).sqrt() * 1.8
                    + p.habitability * 1.6
                    + p.mineral_mult * 0.65
            })
            .collect();
        let w_sum: f64 = weights.iter().sum::<f64>().max(1.0);
        let caps: Vec<usize> = planets
            .iter()
            .map(|p| world.npc_plot_cap_on(&p.id).max(1) as usize)
            .collect();

        let mut counts: Vec<usize> = weights
            .iter()
            .zip(caps.iter())
            .map(|(w, &cap)| ((target_total as f64 * (*w / w_sum)).round() as usize).clamp(1, cap))
            .collect();

        let mut cur_total: usize = counts.iter().sum();
        while cur_total < target_total {
            let mut progressed = false;
            for idx in 0..planets.len() {
                if cur_total >= target_total {
                    break;
                }
                if counts[idx] < caps[idx] {
                    counts[idx] += 1;
                    cur_total += 1;
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        while cur_total > target_total {
            if let Some((idx, _)) = counts
                .iter()
                .enumerate()
                .filter(|&(_, &c)| c > 1)
                .max_by_key(|&(_, &c)| c)
            {
                counts[idx] -= 1;
                cur_total -= 1;
            } else {
                break;
            }
        }

        let mut cohort = Vec::with_capacity(cur_total);
        for (p, n) in planets.iter().zip(counts.into_iter()) {
            // Profession mix adapts naturally to each generated planet's physics
            let (w_mine, w_env, _w_agri) = if p.city_count >= 4 || p.habitability >= 0.56 {
                (0.28, 0.36, 0.36)
            } else if p.mineral_mult >= 1.25 && p.city_count == 0 {
                (0.56, 0.24, 0.20)
            } else if p.water_mult >= 1.25 && p.city_count == 0 {
                (0.32, 0.40, 0.28)
            } else {
                (0.42, 0.32, 0.26)
            };
            let n_mine = ((n as f64) * w_mine).round() as usize;
            let n_env = ((n as f64) * w_env).round() as usize;
            let mut rem_mine = n_mine.min(n);
            let mut rem_env = n_env.min(n - rem_mine);
            let mut rem_agri = n.saturating_sub(rem_mine + rem_env);
            if n >= 3 && rem_agri == 0 {
                if rem_mine > 1 {
                    rem_mine -= 1;
                } else if rem_env > 1 {
                    rem_env -= 1;
                }
                rem_agri += 1;
            }
            for _ in 0..rem_mine {
                cohort.push(("mining_ind", p.id.clone()));
            }
            for _ in 0..rem_env {
                cohort.push(("env_recycle", p.id.clone()));
            }
            for _ in 0..rem_agri {
                cohort.push(("agri_bio", p.id.clone()));
            }
        }
        cohort
    }

    fn seed_initial_actors(
        world: &mut World,
        runner: &mut SimulationRunner,
        store: &mut SqliteStore,
        init_npcs: usize,
    ) -> Result<(), String> {
        let player_home = Self::preferred_player_home_planet(world);
        world.spawn_company(
            "player1",
            "Meridian Pioneer",
            true,
            "mining_ind",
            &player_home,
            10_000.0,
        )?;
        let starter_bundle = PlayerScriptBundle::single_main(STARTER_PLAYER_JS);
        runner.set_player_script("player1", starter_bundle.clone());
        store.save_player_bundle("player1", &starter_bundle)?;
        store.save_player_memory("player1", "{}", true)?;

        // Dynamic NPC cohort distributed across all generated planets within 90% plot cap
        let cohort = Self::allocate_initial_npcs(world, init_npcs);
        for (i, (prof, planet)) in cohort.iter().enumerate() {
            let cid = format!("npc_{i:02}");
            let name = Self::generate_npc_name(world, i as u64);
            world.spawn_company(&cid, name, false, prof, planet, 8_000.0)?;
            let genome = NpcGenome::from_seed(7000 + i as u64 * 97);
            store.save_npc_genome(&cid, &genome)?;
            runner.register_npc(cid, genome);
        }

        Ok(())
    }

    /// 按环境变量创建初始管理员（幂等，已存在则跳过）。
    ///
    /// 需要同时设置 `MERIDIAN_ADMIN_EMAIL` 与 `MERIDIAN_ADMIN_PASSWORD`（≥8 位），
    /// 可选 `MERIDIAN_ADMIN_NICKNAME`（默认 Admin）。优先接管未认领的 player1 公司。
    pub fn seed_admin_from_env(&mut self) -> Result<Option<(String, String)>, String> {
        let email = match std::env::var("MERIDIAN_ADMIN_EMAIL") {
            Ok(v) if !v.trim().is_empty() => v.trim().to_lowercase(),
            _ => return Ok(None),
        };
        let password = match std::env::var("MERIDIAN_ADMIN_PASSWORD") {
            Ok(v) if v.chars().count() >= 8 => v,
            Ok(_) => return Err("MERIDIAN_ADMIN_PASSWORD 少于 8 位".to_string()),
            Err(_) => return Ok(None),
        };
        if self.store.email_taken(&email) {
            return Ok(None);
        }
        let nickname = std::env::var("MERIDIAN_ADMIN_NICKNAME")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| (2..=16).contains(&s.chars().count()))
            .unwrap_or_else(|| "Admin".to_string());
        let (salt, hash) = crate::auth::hash_password(&password)?;
        let now = crate::auth::now_secs();
        let user_id = self
            .store
            .create_user(&email, &nickname, &hash, &salt, "admin", "", now)?;
        let company_id = if self.company_is_unclaimed("player1") {
            "player1".to_string()
        } else {
            format!("u{user_id}")
        };
        self.store.set_user_company(user_id, &company_id)?;
        self.provision_player_company(&company_id, &nickname)?;
        Ok(Some((email, company_id)))
    }

    /// 公司是否还没有归属账号（用于「首个注册者接管 player1」）。
    pub fn company_is_unclaimed(&self, company_id: &str) -> bool {
        self.store.user_by_company(company_id).is_none()
    }

    /// 为新注册账号准备公司：已有公司（如 player1）只补齐 VM/存档，否则新建。
    pub fn provision_player_company(
        &mut self,
        company_id: &str,
        nickname: &str,
    ) -> Result<(), String> {
        if self.world.companies.contains_key(company_id) {
            if !self.runner.players.contains_key(company_id) {
                let bundle = PlayerScriptBundle::single_main(STARTER_PLAYER_JS);
                self.store.save_player_bundle(company_id, &bundle)?;
                self.store.save_player_memory(company_id, "{}", true)?;
                self.saved_player_memories
                    .insert(company_id.to_string(), ("{}".to_string(), true));
                self.runner.set_player_script(company_id, bundle);
            }
            return Ok(());
        }
        let home_pid = Self::preferred_player_home_planet(&self.world);
        self.world
            .spawn_company(company_id, nickname, true, "mining_ind", &home_pid, 10_000.0)?;
        self.world_dirty = true;
        let bundle = PlayerScriptBundle::single_main(STARTER_PLAYER_JS);
        self.store.save_player_bundle(company_id, &bundle)?;
        self.store.save_player_memory(company_id, "{}", true)?;
        self.saved_player_memories
            .insert(company_id.to_string(), ("{}".to_string(), true));
        self.runner.set_player_script(company_id, bundle);
        Ok(())
    }

    /// 按玩家自选「公司名 + 职业 + 行星 + 空地 slot_id」完成一次性开局创企：
    /// 不送工厂、不写死复杂脚本，只发放 1 艘小船、基础资金与对应职业的启动物资包。
    pub fn onboard_player_company(
        &mut self,
        user_id: i64,
        company_id: &str,
        company_name: &str,
        profession: &str,
        planet_id: &str,
        slot_id: u32,
    ) -> Result<(), String> {
        if self.world.companies.contains_key(company_id) {
            self.world.reclaim_placeholder_company(company_id)?;
        }
        let supplies = World::starter_supplies_for_profession(profession);
        self.world.spawn_player_custom(
            company_id,
            company_name,
            profession,
            planet_id,
            slot_id,
            World::PLAYER_STARTER_CASH,
            &supplies,
        )?;
        self.world_dirty = true;
        let bundle = PlayerScriptBundle::single_main(STARTER_PLAYER_JS);
        self.store.save_player_bundle(company_id, &bundle)?;
        self.store.save_player_memory(company_id, "{}", true)?;
        self.saved_player_memories
            .insert(company_id.to_string(), ("{}".to_string(), true));
        self.runner.set_player_script(company_id, bundle);
        self.store.set_user_onboarding(user_id, false)?;
        self.flush_persistence()?;
        Ok(())
    }

    /// 玩家在个人设置选择「重新开始」：按破产 NPC 同等规则清算名下全部资产，重置脚本内存并进入重新开局流程。
    pub fn restart_player_company(
        &mut self,
        user_id: i64,
        company_id: &str,
    ) -> Result<(), String> {
        self.world.liquidate_company(company_id, self.world.tick);
        self.world_dirty = true;
        let bundle = PlayerScriptBundle::single_main(STARTER_PLAYER_JS);
        self.store.save_player_bundle(company_id, &bundle)?;
        self.store.save_player_memory(company_id, "{}", true)?;
        self.saved_player_memories
            .insert(company_id.to_string(), ("{}".to_string(), true));
        self.runner.set_player_script(company_id, bundle);
        self.runner.last_tick_feedback.remove(company_id);
        self.store.set_user_onboarding(user_id, true)?;
        self.flush_persistence()?;
        Ok(())
    }

    pub fn mark_player_memory_saved(&mut self, company_id: &str, memory_json: &str, enabled: bool) {
        self.saved_player_memories
            .insert(company_id.to_string(), (memory_json.to_string(), enabled));
    }

    pub fn mark_world_dirty(&mut self) {
        self.world_dirty = true;
    }

    fn collect_dirty_player_memories(&self) -> Vec<(String, String, bool)> {
        let mut dirty = Vec::new();
        for (cid, pvm) in &self.runner.players {
            let is_dirty = match self.saved_player_memories.get(cid) {
                Some((saved_mem, saved_en)) => {
                    *saved_en != pvm.enabled || saved_mem != &pvm.memory_json
                }
                None => true,
            };
            if is_dirty {
                dirty.push((cid.clone(), pvm.memory_json.clone(), pvm.enabled));
            }
        }
        dirty
    }

    /// Flush any dirty player memories, buffered fills, and pending world state snapshot cleanly to SQLite.
    pub fn flush_persistence(&mut self) -> Result<(), String> {
        let dirty_memories = self.collect_dirty_player_memories();
        if !self.world_dirty
            && dirty_memories.is_empty()
            && self.pending_fills.is_empty()
            && self.pending_bankruptcies.is_empty()
            && self.pending_new_npcs.is_empty()
            && self.pending_persist_ticks == 0
        {
            return Ok(());
        }
        let dirty_refs: Vec<(&str, &str, bool)> = dirty_memories
            .iter()
            .map(|(c, m, e)| (c.as_str(), m.as_str(), *e))
            .collect();
        let new_npc_refs: Vec<(&str, &NpcGenome)> = self
            .pending_new_npcs
            .iter()
            .map(|(c, g)| (c.as_str(), g))
            .collect();
        let world_ref = if self.world_dirty {
            Some(&self.world)
        } else {
            None
        };
        let ticks = self.pending_persist_ticks.max(1);
        self.store.persist_tick_batch(
            &self.pending_fills,
            ticks,
            false,
            &dirty_refs,
            &self.pending_bankruptcies,
            &new_npc_refs,
            world_ref,
        )?;
        self.pending_fills.clear();
        self.pending_bankruptcies.clear();
        self.pending_new_npcs.clear();
        self.pending_persist_ticks = 0;
        if self.world_dirty {
            self.store
                .save_all_npc_memories(&self.runner.npc_memories)?;
        }
        for (cid, mem, en) in dirty_memories {
            self.saved_player_memories.insert(cid, (mem, en));
        }
        self.world_dirty = false;
        Ok(())
    }

    pub fn step_once(&mut self) -> Result<TickBroadcast, String> {
        Ok(self.step_once_opt(true)?.expect("step_once requested broadcast"))
    }

    pub fn step_once_opt(&mut self, build_bcast: bool) -> Result<Option<TickBroadcast>, String> {
        let step_t0 = Instant::now();
        let report = self.runner.step_world(&mut self.world);
        self.world_dirty = true;

        // Dynamic market-driven NPC startups every 24 ticks (respecting 90% per-planet land cap)
        let npc_t0 = Instant::now();
        let new_npcs = if self.world.tick % 24 == 0 {
            self.run_npc_startups()
        } else {
            Vec::new()
        };
        let npc_spawn_ms = npc_t0.elapsed().as_secs_f64() * 1000.0;

        let batch_mode = self.tick_ms < 50;
        let headless = self.headless_fast;
        let save_interval = if headless {
            1000
        } else if batch_mode {
            500
        } else {
            40
        };
        let save_world_now = self.world.tick % save_interval == 0;
        let prune_history_now = self.world.tick % if batch_mode { 100 } else { 25 } == 0;

        let persist_t0 = Instant::now();
        if headless {
            if save_world_now {
                self.store.save_world(&self.world)?;
                self.store
                    .save_all_npc_memories(&self.runner.npc_memories)?;
                self.world_dirty = false;
            }
        } else if batch_mode && !save_world_now && self.pending_persist_ticks < 100 {
            self.pending_fills.extend(report.fills.iter().cloned());
            self.pending_bankruptcies
                .extend(report.bankruptcies.iter().cloned());
            self.pending_new_npcs.extend(new_npcs);
            self.pending_persist_ticks += 1;
        } else {
            let dirty_memories = self.collect_dirty_player_memories();
            let dirty_refs: Vec<(&str, &str, bool)> = dirty_memories
                .iter()
                .map(|(c, m, e)| (c.as_str(), m.as_str(), *e))
                .collect();
            self.pending_fills.extend(report.fills.iter().cloned());
            self.pending_bankruptcies
                .extend(report.bankruptcies.iter().cloned());
            self.pending_new_npcs.extend(new_npcs);
            self.pending_persist_ticks += 1;
            let new_npc_refs: Vec<(&str, &NpcGenome)> = self
                .pending_new_npcs
                .iter()
                .map(|(c, g)| (c.as_str(), g))
                .collect();

            self.store.persist_tick_batch(
                &self.pending_fills,
                self.pending_persist_ticks,
                prune_history_now,
                &dirty_refs,
                &self.pending_bankruptcies,
                &new_npc_refs,
                if save_world_now { Some(&self.world) } else { None },
            )?;
            self.pending_fills.clear();
            self.pending_bankruptcies.clear();
            self.pending_new_npcs.clear();
            self.pending_persist_ticks = 0;

            for (cid, mem, en) in dirty_memories {
                self.saved_player_memories.insert(cid, (mem, en));
            }
            if save_world_now {
                self.store
                    .save_all_npc_memories(&self.runner.npc_memories)?;
                self.world_dirty = false;
            }
        }
        let persist_ms = persist_t0.elapsed().as_secs_f64() * 1000.0;

        let bcast_t0 = Instant::now();
        let bcast = if build_bcast && !headless {
            Some(self.build_broadcast(&report))
        } else {
            None
        };
        let broadcast_ms = bcast_t0.elapsed().as_secs_f64() * 1000.0;
        let total_ms = step_t0.elapsed().as_secs_f64() * 1000.0;

        if headless && self.world.tick % 64 != 0 && !save_world_now {
            self.telemetry.record_tick_light();
        } else {
            let mut player_net = 0.0;
            let mut npc_net = 0.0;
            for c in self.world.companies.values() {
                let nl = from_money(c.cash + c.savings - c.debt);
                if c.is_player {
                    player_net += nl;
                } else {
                    npc_net += nl;
                }
            }
            let open_orders_count: usize = self
                .world
                .stations
                .values()
                .map(|st| {
                    st.bids.values().map(|v| v.len()).sum::<usize>()
                        + st.asks.values().map(|v| v.len()).sum::<usize>()
                })
                .sum();
            let idle_buildings = self
                .world
                .buildings
                .values()
                .filter(|b| b.active && b.idle_ticks > 0)
                .count();
            let fills_qty: u32 = report.fills.iter().map(|f| f.qty).sum();
            let mut timeouts = 0u64;
            let mut ooms = 0u64;
            for out in self.runner.last_player_outputs.values() {
                if out.timed_out {
                    timeouts += 1;
                }
                if out.oom {
                    ooms += 1;
                }
            }
            let phases = TickPhases {
                snapshot_ms: self.runner.last_timing.snapshot_ms,
                npc_ms: self.runner.last_timing.npc_ms,
                players_ms: self.runner.last_timing.players_ms,
                actors_ms: self.runner.last_timing.actors_ms,
                world_tick_ms: self.runner.last_timing.world_tick_ms,
                npc_spawn_ms,
                persist_ms,
                broadcast_ms,
                total_ms,
            };
            let econ = EconomySample {
                tick: self.world.tick,
                cpi: self.world.cpi,
                total_minted: from_money_i128(self.world.ledger.expected_circulation()),
                player_net_liquid: player_net,
                npc_net_liquid: npc_net,
                fills_count: report.fills.len(),
                fills_qty,
                open_orders_count,
                idle_buildings,
                step_total_ms: total_ms,
            };
            self.telemetry.record_tick(
                phases,
                save_world_now,
                self.world.tick,
                timeouts,
                ooms,
                report.rejected_intents,
                econ,
            );
        }

        self.record_company_asset_history();
        if let Some(ref b) = bcast {
            let _ = self.events_tx.send(b.clone());
        }
        Ok(bcast)
    }

    fn respawn_evolved_npc(&mut self) {
        let mut ranked: Vec<(f64, String, String, String)> = self
            .world
            .companies
            .values()
            .filter(|c| !c.is_player)
            .map(|c| {
                let net = from_money(c.cash + c.savings - c.debt);
                (
                    net,
                    c.id.clone(),
                    c.profession.clone(),
                    c.home_planet_id.clone(),
                )
            })
            .collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut seq = self.next_npc_seq;
        while self.world.companies.contains_key(&format!("npc_evo_{seq}")) {
            seq += 1;
        }
        self.next_npc_seq = seq + 1;

        // Preserve ecosystem profession & planet niche diversity dynamically across all generated planets
        let target_niches: Vec<(&'static str, String, usize)> =
            Self::allocate_initial_npcs(&self.world, self.init_npcs)
            .into_iter()
            .fold(HashMap::<(&'static str, String), usize>::new(), |mut acc, pair| {
                *acc.entry(pair).or_insert(0) += 1;
                acc
            })
            .into_iter()
            .map(|((prof, pid), want)| (prof, pid, want))
            .collect();
        if target_niches.is_empty() {
            return;
        }
        let mut best_idx = (seq as usize) % target_niches.len();
        let mut best_deficit: i32 = i32::MIN;
        for off in 0..target_niches.len() {
            let i = ((seq as usize) + off) % target_niches.len();
            let (p, ref pl, want) = target_niches[i];
            if self.world.npc_plot_count_on(pl) >= self.world.npc_plot_cap_on(pl) {
                continue;
            }
            let have = self
                .world
                .companies
                .values()
                .filter(|c| !c.is_player && c.profession == p && c.home_planet_id == *pl)
                .count() as i32;
            let global_have = self
                .world
                .companies
                .values()
                .filter(|c| !c.is_player && c.profession == p)
                .count() as i32;
            let global_bonus = if global_have < 6 { (6 - global_have) * 4 } else { 0 };
            let deficit = (want as i32 - have) + global_bonus;
            if deficit > best_deficit {
                best_deficit = deficit;
                best_idx = i;
            }
        }
        let (prof, ref planet, _) = target_niches[best_idx];
        if let Some((new_cid, genome)) = self.spawn_evolved_company_on(
            prof,
            planet,
            seq,
            &ranked,
            6_000.0 * self.world.cpi.clamp(0.5, 4.0),
        ) {
            let _ = self.store.save_npc_genome(&new_cid, &genome);
            self.world_dirty = true;
        }
    }

    fn generate_npc_name(world: &World, seq: u64) -> String {
        const ONSETS: [&str; 20] = [
            "b", "c", "d", "f", "g", "h", "j", "k", "l", "m",
            "n", "p", "qu", "r", "s", "t", "v", "w", "x", "z",
        ];
        const VOWELS: [&str; 12] = [
            "a", "e", "i", "o", "u", "ae", "io", "au", "ou", "ei", "ya", "ea",
        ];
        const SUFFIXES: [&str; 16] = [
            "", "x", "n", "r", "s", "k", "v", "th", "ra", "on", "ix", "ar", "el", "or", "is", "um",
        ];
        // M = 20*12*20*12*20*12 = 13,824,000 = 2^11 * 3^3 * 5^3.
        // Multiplier A = 5_743_121 has gcd(A, M) == 1 (coprime to 2, 3, 5), giving an exact
        // 1-to-1 bijection over 13.82M 3-syllable English-like words.
        const SPACE: u64 = 13_824_000;
        const MULT: u64 = 5_743_121;
        let seed_mix = (world.world_seed ^ 0x9E37_79B9_7F4A_7C15) % SPACE;

        for attempt in 0u64..64 {
            let v = seq.wrapping_add(attempt.wrapping_mul(1_048_573));
            let epoch = v / SPACE;
            let perm = ((v % SPACE).wrapping_mul(MULT).wrapping_add(seed_mix)) % SPACE;

            let n = perm as usize;
            let o1 = ONSETS[n % 20];
            let v1 = VOWELS[(n / 20) % 12];
            let o2 = ONSETS[(n / 240) % 20];
            let v2 = VOWELS[(n / 4_800) % 12];
            let o3 = ONSETS[(n / 57_600) % 20];
            let v3 = VOWELS[(n / 1_152_000) % 12];
            let suf = if epoch > 0 || attempt > 0 {
                SUFFIXES[((epoch + attempt) as usize) % SUFFIXES.len()]
            } else {
                ""
            };
            let raw = format!("{o1}{v1}{o2}{v2}{o3}{v3}{suf}");
            let mut chars = raw.chars();
            let candidate = match chars.next() {
                Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
                None => "Veklari".to_string(),
            };
            if !world
                .companies
                .values()
                .any(|c| c.name.eq_ignore_ascii_case(&candidate))
            {
                return candidate;
            }
        }
        format!("Vek{:x}", seq)
    }

    fn spawn_evolved_company_on(
        &mut self,
        prof: &str,
        planet: &str,
        seq: u64,
        ranked: &[(f64, String, String, String)],
        seed_credits: f64,
    ) -> Option<(String, NpcGenome)> {
        if self.world.npc_plot_count_on(planet) >= self.world.npc_plot_cap_on(planet) {
            return None;
        }
        let new_cid = format!("npc_evo_{seq}");
        let name = Self::generate_npc_name(&self.world, seq);
        if self
            .world
            .spawn_npc_startup(&new_cid, name, prof, planet, seed_credits)
            .is_err()
        {
            return None;
        }
        let same_prof_elites: Vec<&str> = ranked
            .iter()
            .filter(|r| r.2 == prof)
            .map(|r| r.1.as_str())
            .collect();
        let pool: Vec<&str> = if same_prof_elites.len() >= 2 {
            same_prof_elites
        } else {
            ranked.iter().map(|r| r.1.as_str()).collect()
        };
        let genome = if seq % 4 == 0 && !ranked.is_empty() {
            // Innovator: inherit #1 top company's self-evolved genome + light exploratory mutation
            let top_cid = ranked[0].1.as_str();
            let top_g = self
                .runner
                .npc_memories
                .get(top_cid)
                .and_then(|m| m.active_genome.as_ref())
                .or_else(|| self.runner.npc_genomes.get(top_cid))
                .cloned()
                .unwrap_or_default();
            NpcGenome::crossover_mutate(&top_g, &top_g, seq.wrapping_mul(1315423911), 0.08)
        } else if pool.len() >= 2 && seq % 5 != 0 {
            // Diverse niche-balanced evolution (PSRO / quality-diversity style):
            // preserve top performers across distinct `NpcGenome::niche_bucket` personality quadrants
            // instead of letting a single top-quartile wealth cluster monoculture the whole server.
            let mut niche_elites: std::collections::BTreeMap<(u8, u8), Vec<&str>> =
                std::collections::BTreeMap::new();
            for &cid in &pool {
                if let Some(g) = self
                    .runner
                    .npc_memories
                    .get(cid)
                    .and_then(|m| m.active_genome.as_ref())
                    .or_else(|| self.runner.npc_genomes.get(cid))
                {
                    niche_elites.entry(g.niche_bucket()).or_default().push(cid);
                }
            }
            if niche_elites.is_empty() {
                NpcGenome::from_seed(seq.wrapping_mul(2654435761))
            } else {
                let buckets: Vec<(u8, u8)> = niche_elites.keys().copied().collect();
                let ba = buckets[(seq as usize) % buckets.len()];
                let bb = buckets[((seq as usize) + 1) % buckets.len()];
                let list_a = &niche_elites[&ba];
                let list_b = &niche_elites[&bb];
                let cid_a = list_a[(seq as usize) % list_a.len().min(2).max(1)];
                let cid_b = list_b[((seq as usize) / buckets.len()) % list_b.len().min(2).max(1)];
                let ga = self
                    .runner
                    .npc_memories
                    .get(cid_a)
                    .and_then(|m| m.active_genome.as_ref())
                    .or_else(|| self.runner.npc_genomes.get(cid_a))
                    .cloned()
                    .unwrap_or_default();
                let gb = self
                    .runner
                    .npc_memories
                    .get(cid_b)
                    .and_then(|m| m.active_genome.as_ref())
                    .or_else(|| self.runner.npc_genomes.get(cid_b))
                    .cloned()
                    .unwrap_or_default();
                NpcGenome::crossover_mutate(&ga, &gb, seq.wrapping_mul(1315423911), 0.15)
            }
        } else {
            NpcGenome::from_seed(seq.wrapping_mul(2654435761))
        };
        self.runner.register_npc(new_cid.clone(), genome.clone());
        Some((new_cid, genome))
    }

    /// Market-driven NPC startups on planets with profitable shortages (capped at 90% planet land & `max_npcs`).
    fn run_npc_startups(&mut self) -> Vec<(String, NpcGenome)> {
        let mut spawned = Vec::new();
        let max_global_npcs = self.max_npcs;
        let mut total_npcs = self
            .world
            .companies
            .values()
            .filter(|c| !c.is_player)
            .count();
        if total_npcs >= max_global_npcs {
            return spawned;
        }

        let mut ranked: Vec<(f64, String, String, String)> = self
            .world
            .companies
            .values()
            .filter(|c| !c.is_player)
            .map(|c| {
                let net = from_money(c.cash + c.savings - c.debt);
                (
                    net,
                    c.id.clone(),
                    c.profession.clone(),
                    c.home_planet_id.clone(),
                )
            })
            .collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        let cpi = self.world.cpi.max(0.25);
        let mut profs: Vec<String> = self.world.catalog.professions.keys().cloned().collect();
        profs.sort();
        if profs.is_empty() {
            return spawned;
        }
        let mut planet_order: Vec<(String, u32, f64)> = self
            .world
            .planets
            .values()
            .map(|p| (p.id.clone(), p.city_count, p.habitability))
            .collect();
        planet_order.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.0.cmp(&b.0))
        });
        let total_p_weight: f64 = planet_order
            .iter()
            .map(|(_, cc, hab)| 1.0 + (*cc as f64).sqrt() * 1.8 + *hab * 1.6)
            .sum::<f64>()
            .max(1.0);

        let init_target = (self.init_npcs as f64).max(1.0);
        for (pid, cc, hab) in &planet_order {
            if total_npcs >= max_global_npcs {
                break;
            }
            let Some(p) = self.world.planets.get(pid) else {
                continue;
            };
            let w = 1.0 + (*cc as f64).sqrt() * 1.8 + *hab * 1.6;
            let min_p = ((init_target * w / total_p_weight).round() as usize).max(4);
            let cap_p = self.world.npc_plot_cap_on(pid) as usize;
            let mut cur_on_p = self
                .world
                .companies
                .values()
                .filter(|c| !c.is_player && c.home_planet_id == *pid)
                .count();
            if cur_on_p >= cap_p {
                continue;
            }

            let sid = p.station_id.clone();
            let sys_id = p.system_id.clone();
            let hub_sid = self
                .world
                .systems
                .get(&sys_id)
                .map(|s| s.hub_station_id.clone())
                .unwrap_or_else(|| "ST:HUB".to_string());
            let sys_planets = self
                .world
                .planets
                .values()
                .filter(|pl| pl.system_id == sys_id)
                .count()
                .max(1);
            let sys_soft_cap = sys_planets * 30;
            let mut cur_in_sys = self
                .world
                .companies
                .values()
                .filter(|c| {
                    !c.is_player
                        && self
                            .world
                            .planets
                            .get(&c.home_planet_id)
                            .is_some_and(|pl| pl.system_id == sys_id)
                })
                .count();
            let n_spawn = if cur_on_p < min_p { 2 } else { 1 };

            for _ in 0..n_spawn {
                if total_npcs >= max_global_npcs
                    || cur_on_p >= cap_p
                    || self.world.npc_plot_count_on(pid) >= self.world.npc_plot_cap_on(pid)
                {
                    break;
                }
                // Check there is either a BANK listing or unclaimed plot before picking startup
                let has_land = self
                    .world
                    .planets
                    .get(pid)
                    .map(|pl| {
                        pl.unclaimed_plots_remaining > 0
                            || pl.land_listings.iter().any(|l| l.seller_id == "BANK")
                    })
                    .unwrap_or(false);
                if !has_land {
                    break;
                }

                // Evaluate best profession on this planet using current market prices & shortages
                let (best_prof, best_margin) = {
                    let st_opt = self.world.stations.get(&sid);
                    let hub_opt = self.world.stations.get(&hub_sid);
                    let mut best_prof = profs[0].as_str();
                    let mut best_score = f64::NEG_INFINITY;
                    let mut best_margin = 0.0;
                    for pr_id in &profs {
                        let pr_id = pr_id.as_str();
                        let Some(pr_def) = self.world.catalog.professions.get(pr_id) else {
                            continue;
                        };
                        let have_pr = self
                            .world
                            .companies
                            .values()
                            .filter(|c| !c.is_player && c.home_planet_id == *pid && c.profession == pr_id)
                            .count();
                        let mut top_m = -1.0f64;
                        let mut shortage_bonus = 0.0f64;
                        for btype in &pr_def.starter_buildings {
                            let Some(rids) = self.world.catalog.recipes_by_building.get(btype) else {
                                continue;
                            };
                            for rid in rids {
                                let Some(r) = self.world.catalog.recipes.get(rid) else {
                                    continue;
                                };
                                let inputs_ok = r.inputs.iter().all(|inp| {
                                    inp.item == "waste"
                                        || st_opt
                                            .and_then(|s| s.best_ask(&inp.item))
                                            .is_some()
                                        || hub_opt
                                            .and_then(|h| h.best_ask(&inp.item))
                                            .is_some()
                                });
                                if !inputs_ok && !r.inputs.is_empty() {
                                    continue;
                                }
                                let in_c = r.labor_cost * cpi
                                    + r.power_cost as f64
                                        * st_opt
                                            .and_then(|s| {
                                                s.best_ask("power")
                                                    .or_else(|| s.last_trade_price.get("power").copied())
                                            })
                                            .map(from_money)
                                            .unwrap_or(2.0 * cpi)
                                    + r.inputs
                                        .iter()
                                        .map(|inp| {
                                            let p_est = st_opt
                                                .and_then(|s| {
                                                    s.best_ask(&inp.item)
                                                        .or_else(|| s.last_trade_price.get(&inp.item).copied())
                                                })
                                                .map(from_money)
                                                .unwrap_or_else(|| {
                                                    self.world
                                                        .catalog
                                                        .items
                                                        .get(&inp.item)
                                                        .map(|i| i.ref_price * cpi)
                                                        .unwrap_or(2.0 * cpi)
                                                });
                                            inp.qty as f64 * p_est
                                        })
                                        .sum::<f64>();
                                let out_v: f64 = r
                                    .outputs
                                    .iter()
                                    .map(|o| {
                                        let p_est = st_opt
                                            .map(|s| {
                                                let lp = s
                                                    .last_trade_price
                                                    .get(&o.item)
                                                    .copied()
                                                    .map(from_money)
                                                    .unwrap_or(1.0);
                                                let bb = s.best_bid(&o.item).map(from_money).unwrap_or(0.0);
                                                if s.best_ask(&o.item).is_none() && bb > lp {
                                                    shortage_bonus += 0.25;
                                                    bb.min(lp * 4.0)
                                                } else {
                                                    lp.max(bb)
                                                }
                                            })
                                            .unwrap_or(2.0 * cpi);
                                        o.qty as f64 * p_est
                                    })
                                    .sum();
                                let m = ((out_v - in_c) / in_c.max(1.0)).clamp(-1.0, 3.0);
                                if m > top_m {
                                    top_m = m;
                                }
                            }
                        }
                        // Encourage underrepresented professions locally and globally so no monopoly forms
                        let global_have_pr = self
                            .world
                            .companies
                            .values()
                            .filter(|c| !c.is_player && c.profession == pr_id)
                            .count();
                        let global_target = (total_npcs.max(3) as f64) / 3.0;
                        let local_crowding_pen =
                            (have_pr as f64 / (cur_on_p.max(1) as f64 / 3.0)) * 0.25;
                        let global_crowding_pen =
                            (global_have_pr as f64 / global_target.max(1.0)) * 0.85
                                + if global_have_pr * 2 >= total_npcs.max(6) {
                                    3.0
                                } else {
                                    0.0
                                };
                        let global_scarcity_bonus = if global_have_pr < 8 {
                            (8 - global_have_pr) as f64 * 0.45
                        } else {
                            0.0
                        };
                        let score =
                            top_m + shortage_bonus + global_scarcity_bonus - local_crowding_pen - global_crowding_pen;
                        if score > best_score {
                            best_score = score;
                            best_prof = pr_id;
                            best_margin = top_m + global_scarcity_bonus;
                        }
                    }
                    (best_prof, best_margin)
                };

                let sys_ratio = cur_in_sys as f64 / sys_soft_cap.max(1) as f64;
                let sys_crowding_pen = if cur_in_sys <= sys_soft_cap {
                    sys_ratio * 0.35
                } else {
                    0.35 + ((cur_in_sys - sys_soft_cap) as f64 / 15.0) * 1.2
                };
                if cur_on_p >= min_p && (best_margin - sys_crowding_pen) <= 0.12 {
                    break;
                }

                let mut seq = self.next_npc_seq;
                while self.world.companies.contains_key(&format!("npc_evo_{seq}")) {
                    seq += 1;
                }
                self.next_npc_seq = seq + 1;
                let seed_cash = (6_000.0 * cpi).clamp(3_000.0, 12_000.0);
                if let Some(created) =
                    self.spawn_evolved_company_on(best_prof, pid, seq, &ranked, seed_cash)
                {
                    spawned.push(created);
                    cur_on_p += 1;
                    cur_in_sys += 1;
                    total_npcs += 1;
                } else {
                    break;
                }
            }
        }
        spawned
    }

    pub fn reset_world(&mut self) -> Result<TickBroadcast, String> {
        let catalog = ProductionCatalog::load_from_file(&self.data_path)?;
        self.store.clear_world_and_history()?;
        let _ = self.store.mark_all_users_needs_onboarding();
        self.runner.npc_genomes.clear();
        self.runner.npc_memories.clear();
        self.runner.extra_intents.clear();
        self.runner.last_player_outputs.clear();

        let mut new_world = World::new_generated(catalog, generate_world_seed());
        Self::seed_initial_actors(&mut new_world, &mut self.runner, &mut self.store, self.init_npcs)?;
        self.store.save_world(&new_world)?;
        self.world = new_world;
        self.next_npc_seq = 100;
        self.saved_player_memories.clear();
        self.saved_player_memories
            .insert("player1".to_string(), ("{}".to_string(), true));
        self.world_dirty = false;
        self.telemetry.reset_history();

        let empty_rep = TickReport {
            tick: self.world.tick,
            fills: Vec::new(),
            bankruptcies: Vec::new(),
            rejected_intents: 0,
            rejected_by_company: HashMap::new(),
            cpi: self.world.cpi,
        };
        let bcast = self.build_broadcast(&empty_rep);
        let _ = self.events_tx.send(bcast.clone());
        Ok(bcast)
    }

    pub fn primary_hub_station_id(&self) -> String {
        self.world
            .systems
            .get("S1")
            .or_else(|| self.world.systems.values().next())
            .map(|s| s.hub_station_id.clone())
            .unwrap_or_else(|| "ST:HUB".to_string())
    }

    pub fn system_summaries(&self) -> Vec<StarSystemView> {
        let mut out: Vec<StarSystemView> = self
            .world
            .systems
            .values()
            .map(|s| StarSystemView {
                id: s.id.clone(),
                name: s.name.clone(),
                star_class: s.star_class.clone(),
                luminosity: s.luminosity,
                x: s.x,
                y: s.y,
                hub_station_id: s.hub_station_id.clone(),
                hub_orbit_radius: s.hub_orbit_radius,
                hub_orbit_days: s.hub_orbit_days,
                hub_orbit_angle: s.hub_orbit_angle,
            })
            .collect();
        if out.is_empty() {
            out.push(StarSystemView {
                id: "S1".to_string(),
                name: "新伊甸星系".to_string(),
                star_class: "G2V 黄矮星".to_string(),
                luminosity: 1.0,
                x: 0.0,
                y: 0.0,
                hub_station_id: "ST:HUB".to_string(),
                hub_orbit_radius: self.world.hub_orbit_radius,
                hub_orbit_days: self.world.hub_orbit_days,
                hub_orbit_angle: self.world.hub_orbit_angle,
            });
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn planet_summaries(&self) -> Vec<PlanetSummary> {
        let mut out: Vec<PlanetSummary> = self
            .world
            .planets
            .values()
            .map(|p| PlanetSummary {
                id: p.id.clone(),
                system_id: p.system_id.clone(),
                name: p.name.clone(),
                archetype: p.archetype.clone(),
                wealth_tier: p.wealth_tier,
                prosperity: p.prosperity,
                population: p.population,
                treasury: from_money(p.treasury),
                bank_reserves: from_money(p.bank.reserves),
                bank_rate_bps: p.bank.annual_rate_bps,
                waste_backlog: p.waste_backlog,
                unclaimed_plots: p.unclaimed_plots_remaining,
                orbit_radius: p.orbit_radius,
                orbit_angle: p.orbit_angle,
                habitability: p.habitability,
                solar_mult: p.solar_mult,
                mineral_mult: p.mineral_mult,
                water_mult: p.water_mult,
                ocean_ratio: p.ocean_ratio,
                rotation_days: p.rotation_days,
                visual_seed: p.visual_seed,
                city_count: p.city_count,
                city_level: p.city_level,
                city_capacity: p.city_capacity,
                demands: p.last_demands.clone(),
                last_bought: p.last_bought.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.orbit_radius.partial_cmp(&b.orbit_radius).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.id.cmp(&b.id)));
        out
    }

    pub fn leaderboard(&self) -> Vec<LeaderboardRow> {
        let mut order_counts: HashMap<&str, usize> = HashMap::new();
        for st in self.world.stations.values() {
            for o in st.bids.values().chain(st.asks.values()).flat_map(|v| v.iter()) {
                *order_counts.entry(o.owner_id.as_str()).or_insert(0) += 1;
            }
        }
        let mut rows: Vec<LeaderboardRow> = self
            .world
            .companies
            .values()
            .map(|c| {
                let buildings_count = c
                    .plots
                    .iter()
                    .filter_map(|pid| self.world.plots.get(pid))
                    .map(|pl| pl.building_ids.len())
                    .sum();
                LeaderboardRow {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    is_player: c.is_player,
                    home_planet_id: c.home_planet_id.clone(),
                    net_liquid: from_money(c.cash + c.savings - c.debt),
                    plots_count: c.plots.len(),
                    buildings_count,
                    open_orders_count: order_counts.get(c.id.as_str()).copied().unwrap_or(0),
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            b.net_liquid
                .partial_cmp(&a.net_liquid)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        });
        rows
    }

    pub fn market_tickers(&self) -> Vec<MarketTickerRow> {
        let mut rows = Vec::new();
        for (sid, st) in &self.world.stations {
            for item_id in self.world.catalog.items.keys() {
                let fallback = to_money_f(
                    self.world
                        .catalog
                        .items
                        .get(item_id)
                        .map(|i| i.ref_price)
                        .unwrap_or(1.0),
                );
                let q = st.quote(item_id, fallback);
                rows.push(MarketTickerRow {
                    station_id: sid.clone(),
                    item_id: item_id.clone(),
                    best_bid: q.best_bid.map(from_money),
                    best_ask: q.best_ask.map(from_money),
                    last_price: from_money(q.last_price),
                    vol_50t: q.vol_50t,
                });
            }
        }
        rows.sort_by(|a, b| a.station_id.cmp(&b.station_id).then(a.item_id.cmp(&b.item_id)));
        rows
    }

    pub fn admin_grant_cash(&mut self, company_id: &str, amount: f64) -> Result<f64, String> {
        if !amount.is_finite() || amount <= 0.0 || amount > 1e12 {
            return Err("amount must be a positive finite number <= 1e12".to_string());
        }
        let Some(comp) = self.world.companies.get_mut(company_id) else {
            return Err(format!("Company '{company_id}' not found"));
        };
        let add = meridian_core::types::to_money(amount);
        comp.cash = comp.cash.saturating_add(add);
        let new_cash = from_money(comp.cash);
        tracing::info!(
            "[ADMIN] 向公司 {company_id} 发放现金 +{amount:.2} Cr（当前 {new_cash:.2} Cr）"
        );
        Ok(new_cash)
    }

    fn estimate_company_assets(&self, c: &meridian_core::Company) -> (f64, f64) {
        let net_liquid = from_money(c.cash + c.savings - c.debt);
        let mut plots_val = 0.0f64;
        let mut blds_val = 0.0f64;
        let cpi = self.world.cpi.max(0.25);
        for pid in &c.plots {
            let Some(pl) = self.world.plots.get(pid) else {
                continue;
            };
            if let Some(p) = self.world.planets.get(&pl.planet_id) {
                plots_val += from_money(p.primary_land_price(self.world.cpi));
            }
            let sid = format!("ST:{}", pl.planet_id);
            for bid in &pl.building_ids {
                if let Some(b) = self.world.buildings.get(bid) {
                    if let Some(bd) = self.world.catalog.buildings.get(&b.building_type) {
                        let mat_val: f64 = bd
                            .build_cost
                            .iter()
                            .map(|io| from_money(self.world.reference_price_for(&sid, &io.item)) * io.qty as f64)
                            .sum();
                        let dur_ratio = (b.durability / 100.0).clamp(0.1, 1.0);
                        blds_val += (mat_val + 80.0 * cpi) * dur_ratio;
                    }
                }
            }
        }
        let home_sid = format!("ST:{}", c.home_planet_id);
        let mut ships_val = 0.0f64;
        let mut inv_val = 0.0f64;
        for s in &c.ships {
            let hull_px = from_money(self.world.reference_price_for(&home_sid, s.size.item_id()));
            ships_val += hull_px * (s.durability / 100.0).clamp(0.25, 1.0);
            let cargo_sid = if s.location.starts_with("ST:") {
                s.location.clone()
            } else {
                format!("ST:{}", s.location)
            };
            for (it, &q) in &s.cargo {
                if q > 0 {
                    inv_val += from_money(self.world.reference_price_for(&cargo_sid, it)) * q as f64;
                }
            }
        }
        for (pid, m) in &c.ground_inv {
            let sid = format!("ST:{pid}");
            for (it, &q) in m {
                if q > 0 {
                    inv_val += from_money(self.world.reference_price_for(&sid, it)) * q as f64;
                }
            }
        }
        for (sid, m) in &c.station_inv {
            for (it, &q) in m {
                if q > 0 {
                    inv_val += from_money(self.world.reference_price_for(sid, it)) * q as f64;
                }
            }
        }
        (net_liquid, net_liquid + plots_val + blds_val + ships_val + inv_val)
    }

    fn record_company_asset_history(&mut self) {
        let tick = self.world.tick;
        let samples: Vec<(String, f64, f64)> = self
            .world
            .companies
            .values()
            .map(|c| {
                let (liq, assets) = self.estimate_company_assets(c);
                (c.id.clone(), liq, assets)
            })
            .collect();
        self.company_asset_history
            .retain(|cid, _| self.world.companies.contains_key(cid));
        for (cid, liq, assets) in samples {
            let hist = self.company_asset_history.entry(cid).or_default();
            hist.push_back((tick, liq, assets));
            while hist.len() > 51 {
                hist.pop_front();
            }
        }
    }

    pub fn admin_overview(&mut self) -> serde_json::Value {
        let ov_t0 = Instant::now();
        let mut order_counts_by_owner: HashMap<String, usize> = HashMap::new();
        let mut open_orders_by_owner: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
        let mut station_stats = serde_json::Map::new();

        for (sid, st) in &self.world.stations {
            let mut bid_count = 0usize;
            let mut ask_count = 0usize;
            for o in st.bids.values().flat_map(|v| v.iter()) {
                bid_count += 1;
                *order_counts_by_owner.entry(o.owner_id.clone()).or_insert(0) += 1;
                open_orders_by_owner
                    .entry(o.owner_id.clone())
                    .or_default()
                    .push(serde_json::json!({
                        "order_id": o.order_id,
                        "station_id": sid,
                        "item_id": o.item_id,
                        "side": "buy",
                        "price": from_money(o.price),
                        "qty": o.total_qty,
                        "remaining_qty": o.qty,
                    }));
            }
            for o in st.asks.values().flat_map(|v| v.iter()) {
                ask_count += 1;
                *order_counts_by_owner.entry(o.owner_id.clone()).or_insert(0) += 1;
                open_orders_by_owner
                    .entry(o.owner_id.clone())
                    .or_default()
                    .push(serde_json::json!({
                        "order_id": o.order_id,
                        "station_id": sid,
                        "item_id": o.item_id,
                        "side": "sell",
                        "price": from_money(o.price),
                        "qty": o.total_qty,
                        "remaining_qty": o.qty,
                    }));
            }
            station_stats.insert(
                sid.clone(),
                serde_json::json!({
                    "station_id": sid,
                    "bid_orders": bid_count,
                    "ask_orders": ask_count,
                }),
            );
        }

        let mut planets_detail: Vec<serde_json::Value> = self
            .world
            .planets
            .values()
            .map(|p| {
                serde_json::json!({
                    "id": p.id,
                    "system_id": p.system_id,
                    "name": p.name,
                    "archetype": p.archetype,
                    "habitability": p.habitability,
                    "city_count": p.city_count,
                    "orbit_radius": p.orbit_radius,
                    "population": p.population,
                    "wealth_tier": p.wealth_tier,
                    "prosperity": p.prosperity,
                    "treasury": from_money(p.treasury),
                    "bank_reserves": from_money(p.bank.reserves),
                    "bank_deposits": from_money(p.bank.total_deposits),
                    "bank_loans": from_money(p.bank.total_loans),
                    "bank_rate_bps": p.bank.annual_rate_bps,
                    "waste_backlog": p.waste_backlog,
                    "unclaimed_plots": p.unclaimed_plots_remaining,
                    "land_listings_count": p.land_listings.len(),
                    "primary_land_price": from_money(p.primary_land_price(self.world.cpi)),
                    "demands": p.last_demands,
                })
            })
            .collect();
        planets_detail.sort_by(|a, b| {
            a["id"]
                .as_str()
                .unwrap_or("")
                .cmp(b["id"].as_str().unwrap_or(""))
        });

        let companies_detail: Vec<serde_json::Value> = self
            .world
            .companies
            .values()
            .map(|c| {
                let blds: Vec<serde_json::Value> = c
                    .plots
                    .iter()
                    .filter_map(|pid| self.world.plots.get(pid))
                    .flat_map(|pl| pl.building_ids.iter().filter_map(|bid| self.world.buildings.get(bid)))
                    .map(|b| {
                        serde_json::json!({
                            "id": b.id,
                            "planet_id": b.planet_id,
                            "building_type": b.building_type,
                            "recipe_id": b.recipe_id,
                            "active": b.active,
                            "active_batch": b.active_batch,
                            "progress": b.progress,
                            "idle_ticks": b.idle_ticks,
                            "efficiency": b.efficiency,
                            "stall_reason": self.world.building_stall_reason(c, b),
                        })
                    })
                    .collect();

                let ships: Vec<serde_json::Value> = c
                    .ships
                    .iter()
                    .map(|s| {
                        serde_json::json!({
                            "id": s.id,
                            "size": format!("{:?}", s.size).to_lowercase(),
                            "capacity": s.capacity(),
                            "location": s.location,
                            "durability": s.durability,
                            "busy_until": s.busy_until,
                            "is_busy": s.is_busy(self.world.tick),
                            "fuel": s.fuel,
                            "fuel_capacity": s.fuel_capacity(),
                            "cargo": s.cargo,
                        })
                    })
                    .collect();

                let ground_inv: serde_json::Map<String, serde_json::Value> = c
                    .ground_inv
                    .iter()
                    .filter_map(|(pid, m)| {
                        let nz: serde_json::Map<String, serde_json::Value> = m
                            .iter()
                            .filter(|(_, q)| **q > 0)
                            .map(|(k, &q)| (k.clone(), serde_json::json!(q)))
                            .collect();
                        if nz.is_empty() {
                            None
                        } else {
                            Some((pid.clone(), serde_json::Value::Object(nz)))
                        }
                    })
                    .collect();

                let station_inv: serde_json::Map<String, serde_json::Value> = c
                    .station_inv
                    .iter()
                    .filter_map(|(sid, m)| {
                        let nz: serde_json::Map<String, serde_json::Value> = m
                            .iter()
                            .filter(|(_, q)| **q > 0)
                            .map(|(k, &q)| (k.clone(), serde_json::json!(q)))
                            .collect();
                        if nz.is_empty() {
                            None
                        } else {
                            Some((sid.clone(), serde_json::Value::Object(nz)))
                        }
                    })
                    .collect();

                let player_script = if c.is_player {
                    self.runner.players.get(&c.id).map(|pvm| {
                        let out = self.runner.last_player_outputs.get(&c.id);
                        serde_json::json!({
                            "enabled": pvm.enabled,
                            "modules_count": pvm.bundle.modules.len(),
                            "memory_bytes": pvm.memory_json.len(),
                            "logs_count": out.map(|o| o.logs.len()).unwrap_or(0),
                            "cpu_used_ms": out.map(|o| o.cpu_used_ms).unwrap_or(0.0),
                            "cpu_bucket_ms": pvm.effective_cpu_bucket_ms(&self.runner.config),
                            "cpu_bucket_limit_ms": self.runner.config.cpu_bucket_limit_ms(),
                            "error": out.and_then(|o| o.error.clone()),
                            "timed_out": out.map(|o| o.timed_out).unwrap_or(false),
                            "oom": out.map(|o| o.oom).unwrap_or(false),
                        })
                    })
                } else {
                    None
                };

                let npc_genome = if !c.is_player {
                    self.runner.npc_genomes.get(&c.id).cloned()
                } else {
                    None
                };

                let plots_detail: Vec<serde_json::Value> = c
                    .plots
                    .iter()
                    .filter_map(|pid| self.world.plots.get(pid))
                    .map(|pl| {
                        let used: u32 = pl
                            .building_ids
                            .iter()
                            .filter_map(|bid| self.world.buildings.get(bid))
                            .filter_map(|b| self.world.catalog.buildings.get(&b.building_type))
                            .map(|bd| bd.slots_used)
                            .sum::<u32>()
                            + pl.jobs
                                .iter()
                                .filter_map(|j| self.world.catalog.buildings.get(&j.building_type))
                                .map(|bd| bd.slots_used)
                                .sum::<u32>();
                        serde_json::json!({
                            "id": pl.id,
                            "planet_id": pl.planet_id,
                            "slot_id": pl.slot_id,
                            "terrain_name": pl.terrain_name,
                            "used_slots": used,
                            "capacity": pl.capacity,
                            "buildings_count": pl.building_ids.len(),
                        })
                    })
                    .collect();

                let (net_liquid_f, estimated_assets) = self.estimate_company_assets(c);
                let cur_tick = self.world.tick;
                let (cash_g_50, assets_g_50, cash_pct_50, assets_pct_50, growth_win) = self
                    .company_asset_history
                    .get(&c.id)
                    .and_then(|hist| {
                        hist.iter()
                            .find(|(t, _, _)| cur_tick.saturating_sub(*t) <= 50)
                            .or_else(|| hist.front())
                    })
                    .map(|(old_t, old_liq, old_assets)| {
                        let dg_cash = net_liquid_f - *old_liq;
                        let dg_assets = estimated_assets - *old_assets;
                        let pct_cash = if old_liq.abs() > 1.0 {
                            (dg_cash / old_liq.abs()) * 100.0
                        } else {
                            0.0
                        };
                        let pct_assets = if old_assets.abs() > 1.0 {
                            (dg_assets / old_assets.abs()) * 100.0
                        } else {
                            0.0
                        };
                        (dg_cash, dg_assets, pct_cash, pct_assets, cur_tick.saturating_sub(*old_t))
                    })
                    .unwrap_or((0.0, 0.0, 0.0, 0.0, 0));

                serde_json::json!({
                    "id": c.id,
                    "name": c.name,
                    "is_player": c.is_player,
                    "profession": c.profession,
                    "home_planet_id": c.home_planet_id,
                    "cash": from_money(c.cash),
                    "savings": from_money(c.savings),
                    "debt": from_money(c.debt),
                    "net_liquid": net_liquid_f,
                    "estimated_assets": estimated_assets,
                    "cash_growth_50t": cash_g_50,
                    "assets_growth_50t": assets_g_50,
                    "cash_growth_pct_50t": cash_pct_50,
                    "assets_growth_pct_50t": assets_pct_50,
                    "growth_window_ticks": growth_win,
                    "distress_ticks": c.distress_ticks,
                    "open_orders": open_orders_by_owner.get(&c.id).cloned().unwrap_or_default(),
                    "plots_count": c.plots.len(),
                    "plots": plots_detail,
                    "open_orders_count": order_counts_by_owner.get(&c.id).copied().unwrap_or(0),
                    "buildings": blds,
                    "ships": ships,
                    "ground_inv": ground_inv,
                    "station_inv": station_inv,
                    "player_script": player_script,
                    "npc_genome": npc_genome,
                })
            })
            .collect();

        let mut companies_sorted = companies_detail;
        companies_sorted.sort_by(|a, b| {
            let va = a["net_liquid"].as_f64().unwrap_or(0.0);
            let vb = b["net_liquid"].as_f64().unwrap_or(0.0);
            vb.partial_cmp(&va).unwrap_or(std::cmp::Ordering::Equal)
        });

        let in_flight: Vec<serde_json::Value> = self
            .world
            .in_flight
            .iter()
            .map(|f| {
                serde_json::json!({
                    "ship_id": f.ship_id,
                    "owner_id": f.owner_id,
                    "from": f.from,
                    "to": f.to,
                    "arrival_tick": f.arrival_tick,
                    "cargo": f.cargo,
                })
            })
            .collect();

        // Macro economy & supply-chain bottleneck telemetry
        let mut total_buildings = 0usize;
        let mut active_buildings = 0usize;
        let mut idle_buildings = 0usize;
        let mut running_buildings = 0usize;
        let mut stalled_buildings = 0usize;
        let mut paused_buildings = 0usize;
        let mut buildings_by_type: BTreeMap<String, [usize; 4]> = BTreeMap::new(); // [total, running, stalled, paused]
        let mut missing_inputs: HashMap<String, usize> = HashMap::new();
        for b in self.world.buildings.values() {
            total_buildings += 1;
            let entry = buildings_by_type.entry(b.building_type.clone()).or_insert([0; 4]);
            entry[0] += 1;
            if b.active {
                active_buildings += 1;
                if b.idle_ticks > 0 {
                    idle_buildings += 1;
                    stalled_buildings += 1;
                    entry[2] += 1;
                    if let (Some(r), Some(comp)) = (
                        self.world.catalog.recipes.get(&b.recipe_id),
                        self.world.companies.get(&b.owner_id),
                    ) {
                        for inp in &r.inputs {
                            if comp.ground_qty(&b.planet_id, &inp.item) < inp.qty {
                                *missing_inputs.entry(inp.item.clone()).or_insert(0) += 1;
                            }
                        }
                        if r.power_cost > 0 && comp.ground_qty(&b.planet_id, "power") < r.power_cost {
                            *missing_inputs.entry("power".to_string()).or_insert(0) += 1;
                        }
                    }
                } else {
                    running_buildings += 1;
                    entry[1] += 1;
                }
            } else {
                paused_buildings += 1;
                entry[3] += 1;
            }
        }
        let buildings_by_type_json: serde_json::Map<String, serde_json::Value> = buildings_by_type
            .into_iter()
            .map(|(bt, [t, r, s, p])| {
                (
                    bt,
                    serde_json::json!({
                        "total": t,
                        "running": r,
                        "stalled": s,
                        "paused": p,
                    }),
                )
            })
            .collect();
        let operating_rate_pct = if total_buildings > 0 {
            (running_buildings as f64 / total_buildings as f64) * 100.0
        } else {
            0.0
        };
        let stall_rate_pct = if total_buildings > 0 {
            ((stalled_buildings + paused_buildings) as f64 / total_buildings as f64) * 100.0
        } else {
            0.0
        };
        let mut missing_inputs_top: Vec<serde_json::Value> = missing_inputs
            .into_iter()
            .map(|(item_id, count)| serde_json::json!({ "item_id": item_id, "idle_count": count }))
            .collect();
        missing_inputs_top.sort_by(|a, b| {
            b["idle_count"]
                .as_u64()
                .unwrap_or(0)
                .cmp(&a["idle_count"].as_u64().unwrap_or(0))
        });
        missing_inputs_top.truncate(10);

        let mut prof_npc_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut player_net_liquid = 0.0;
        let mut npc_net_liquid = 0.0;
        let mut player_count = 0usize;
        let mut npc_count = 0usize;
        for c in self.world.companies.values() {
            let nl = from_money(c.cash + c.savings - c.debt);
            if c.is_player {
                player_count += 1;
                player_net_liquid += nl;
            } else {
                npc_count += 1;
                npc_net_liquid += nl;
                *prof_npc_counts.entry(c.profession.clone()).or_insert(0) += 1;
            }
        }
        let total_developable_plots: u32 = self.world.planets.values().map(|p| p.total_developable_plots).sum();
        let total_unclaimed_plots: u32 = self.world.planets.values().map(|p| p.unclaimed_plots_remaining).sum();
        let total_listed_plots: usize = self.world.planets.values().map(|p| p.land_listings.len()).sum();
        let owned_plots = self.world.plots.values().filter(|pl| pl.owner_id.is_some()).count();

        let mut total_ships = 0usize;
        let mut busy_ships = 0usize;
        let mut ships_small = 0usize;
        let mut ships_medium = 0usize;
        let mut ships_large = 0usize;
        let mut total_cash = 0.0f64;
        let mut total_savings = 0.0f64;
        let mut total_debt = 0.0f64;
        for c in self.world.companies.values() {
            total_cash += from_money(c.cash);
            total_savings += from_money(c.savings);
            total_debt += from_money(c.debt);
            for s in &c.ships {
                total_ships += 1;
                if s.is_busy(self.world.tick) {
                    busy_ships += 1;
                }
                match s.size {
                    ShipSize::Small => ships_small += 1,
                    ShipSize::Medium => ships_medium += 1,
                    ShipSize::Large => ships_large += 1,
                }
            }
        }
        let ship_utilization_pct = if total_ships > 0 {
            (busy_ships as f64 / total_ships as f64) * 100.0
        } else {
            0.0
        };

        let mut total_population = 0.0f64;
        let mut total_treasuries = 0.0f64;
        let mut total_bank_reserves = 0.0f64;
        let mut total_city_demand_qty = 0u64;
        let mut total_city_bought_qty = 0u64;
        let mut planet_fulfillment: Vec<serde_json::Value> = Vec::new();
        let mut sorted_pids: Vec<&String> = self.world.planets.keys().collect();
        sorted_pids.sort();
        for pid in sorted_pids {
            let p = &self.world.planets[pid];
            total_population += p.population;
            total_treasuries += from_money(p.treasury);
            total_bank_reserves += from_money(p.bank.reserves);
            let mut dq = 0u64;
            let mut bq = 0u64;
            for (it, &q) in &p.last_demands {
                let q64 = q as u64;
                let got = (p.last_bought.get(it).copied().unwrap_or(0) as u64).min(q64);
                dq += q64;
                bq += got;
            }
            total_city_demand_qty += dq;
            total_city_bought_qty += bq;
            let fpct = if dq > 0 { (bq as f64 / dq as f64) * 100.0 } else { 0.0 };
            planet_fulfillment.push(serde_json::json!({
                "planet_id": p.id,
                "name": p.name,
                "wealth_tier": p.wealth_tier,
                "population": p.population,
                "treasury": from_money(p.treasury),
                "waste_backlog": p.waste_backlog,
                "demand_qty": dq,
                "bought_qty": bq,
                "fulfillment_pct": fpct,
            }));
        }
        let demand_fulfillment_pct = if total_city_demand_qty > 0 {
            (total_city_bought_qty as f64 / total_city_demand_qty as f64) * 100.0
        } else {
            0.0
        };
        let total_bid_orders: usize = self.world.stations.values().map(|s| s.bids.values().map(|v| v.len()).sum::<usize>()).sum();
        let total_ask_orders: usize = self.world.stations.values().map(|s| s.asks.values().map(|v| v.len()).sum::<usize>()).sum();

        // Player sandbox summary
        let mut active_scripts = 0usize;
        let mut total_cpu_used_ms = 0.0;
        let mut max_script_cpu_ms = 0.0;
        let mut max_script_company: Option<String> = None;
        for (cid, pvm) in &self.runner.players {
            if pvm.enabled {
                active_scripts += 1;
            }
            if let Some(out) = self.runner.last_player_outputs.get(cid) {
                total_cpu_used_ms += out.cpu_used_ms;
                if out.cpu_used_ms > max_script_cpu_ms {
                    max_script_cpu_ms = out.cpu_used_ms;
                    max_script_company = Some(cid.clone());
                }
            }
        }

        // Registered user accounts & active sessions
        let now_s = crate::auth::now_secs();
        let users = self.store.list_all_users();
        let active_sessions = self.store.list_active_sessions(now_s);
        let (ws_total, ws_by_company) = self.telemetry.ws_counts();
        let mut sess_by_user: HashMap<i64, Vec<&crate::storage::SessionRow>> = HashMap::new();
        for s in &active_sessions {
            sess_by_user.entry(s.user_id).or_default().push(s);
        }
        let accounts: Vec<serde_json::Value> = users
            .iter()
            .map(|u| {
                let us = sess_by_user.get(&u.id);
                let sess_count = us.map(|v| v.len()).unwrap_or(0);
                let last_seen = us.and_then(|v| v.iter().map(|s| s.last_seen_at).max());
                let user_agents: Vec<&str> = us
                    .map(|v| v.iter().map(|s| s.user_agent.as_str()).take(3).collect())
                    .unwrap_or_default();
                let comp = self.world.companies.get(&u.company_id);
                let script_enabled = self
                    .runner
                    .players
                    .get(&u.company_id)
                    .map(|p| p.enabled)
                    .unwrap_or(false);
                serde_json::json!({
                    "id": u.id,
                    "email": u.email,
                    "nickname": u.nickname,
                    "role": u.role,
                    "status": u.status,
                    "company_id": u.company_id,
                    "company_name": comp.map(|c| c.name.as_str()).unwrap_or(&u.company_id),
                    "net_liquid": comp.map(|c| from_money(c.cash + c.savings - c.debt)).unwrap_or(0.0),
                    "script_enabled": script_enabled,
                    "created_at": u.created_at,
                    "last_login_at": u.last_login_at,
                    "last_seen_at": last_seen,
                    "active_sessions": sess_count,
                    "ws_connections": ws_by_company.get(&u.company_id).copied().unwrap_or(0),
                    "user_agents": user_agents,
                })
            })
            .collect();

        let (dur_last, dur_avg, dur_p95, dur_max) = self.telemetry.duration_stats_ms();
        let tps = self.telemetry.tps();
        let cpu = self.telemetry.sample_cpu();
        let memory = self.telemetry.sample_memory();
        let storage = self.telemetry.storage_sizes(self.store.db_path.as_deref());
        let recent_trades = self.store.recent_trades(60);
        let overview_gen_ms = ov_t0.elapsed().as_secs_f64() * 1000.0;

        serde_json::json!({
            "tick": self.world.tick,
            "cpi": self.world.cpi,
            "paused": self.paused,
            "tick_ms": self.tick_ms,
            "headless_fast": self.headless_fast,
            "conservation_error": self.world.conservation_error(),
            "total_minted": from_money_i128(self.world.ledger.expected_circulation()),
            "ledger": {
                "total_minted": from_money_i128(self.world.ledger.total_minted),
                "total_burned": from_money_i128(self.world.ledger.total_burned),
                "total_trade_fees": from_money_i128(self.world.ledger.total_trade_fees),
                "total_storage_fees": from_money_i128(self.world.ledger.total_storage_fees),
                "total_wages_paid": from_money_i128(self.world.ledger.total_wages_paid),
            },
            "runtime": {
                "uptime_secs": self.telemetry.started_at.elapsed().as_secs(),
                "tps": tps,
                "tick_last_ms": dur_last,
                "tick_avg_ms": dur_avg,
                "tick_p95_ms": dur_p95,
                "tick_max_ms": dur_max,
                "phases": self.telemetry.last_phases,
                "cpu": cpu,
                "memory": memory,
                "storage": storage,
                "last_persisted_tick": self.telemetry.last_persisted_tick,
                "last_persisted_ago_secs": self.telemetry.last_persisted_at.elapsed().as_secs(),
                "ws_total": ws_total,
                "ws_by_company": ws_by_company,
                "users_total": users.len(),
                "active_sessions": active_sessions.len(),
                "sandbox": {
                    "active_scripts": active_scripts,
                    "total_cpu_used_ms": total_cpu_used_ms,
                    "max_script_cpu_ms": max_script_cpu_ms,
                    "max_script_company": max_script_company,
                    "total_timeouts": self.telemetry.total_js_timeouts,
                    "total_ooms": self.telemetry.total_js_ooms,
                    "total_rejected_intents": self.telemetry.total_rejected_intents,
                },
                "overview_gen_ms": overview_gen_ms,
            },
            "supply_chain": {
                "player_count": player_count,
                "npc_count": npc_count,
                "player_net_liquid": player_net_liquid,
                "npc_net_liquid": npc_net_liquid,
                "total_buildings": total_buildings,
                "active_buildings": active_buildings,
                "idle_buildings": idle_buildings,
                "running_buildings": running_buildings,
                "stalled_buildings": stalled_buildings,
                "paused_buildings": paused_buildings,
                "operating_rate_pct": operating_rate_pct,
                "stall_rate_pct": stall_rate_pct,
                "buildings_by_type": buildings_by_type_json,
                "missing_inputs_top": missing_inputs_top,
                "profession_npc_counts": prof_npc_counts,
                "total_developable_plots": total_developable_plots,
                "owned_plots": owned_plots,
                "total_unclaimed_plots": total_unclaimed_plots,
                "total_listed_plots": total_listed_plots,
            },
            "global_metrics": {
                "operating_rate_pct": operating_rate_pct,
                "stall_rate_pct": stall_rate_pct,
                "running_buildings": running_buildings,
                "stalled_buildings": stalled_buildings,
                "paused_buildings": paused_buildings,
                "total_buildings": total_buildings,
                "buildings_by_type": buildings_by_type_json,
                "demand_fulfillment_pct": demand_fulfillment_pct,
                "total_city_demand_qty": total_city_demand_qty,
                "total_city_bought_qty": total_city_bought_qty,
                "total_population": total_population,
                "planet_fulfillment": planet_fulfillment,
                "total_ships": total_ships,
                "busy_ships": busy_ships,
                "ship_utilization_pct": ship_utilization_pct,
                "ships_by_size": {
                    "small": ships_small,
                    "medium": ships_medium,
                    "large": ships_large,
                },
                "in_flight_count": self.world.in_flight.len(),
                "total_bid_orders": total_bid_orders,
                "total_ask_orders": total_ask_orders,
                "total_open_orders": total_bid_orders + total_ask_orders,
                "total_cash": total_cash,
                "total_savings": total_savings,
                "total_debt": total_debt,
                "total_treasuries": total_treasuries,
                "total_bank_reserves": total_bank_reserves,
            },
            "economy_history": self.telemetry.economy_history,
            "accounts": accounts,
            "recent_trades": recent_trades,
            "systems": self.system_summaries(),
            "hub_orbit_radius": self.world.hub_orbit_radius,
            "planets": planets_detail,
            "stations": station_stats,
            "companies": companies_sorted,
            "market_tickers": self.market_tickers(),
            "in_flight": in_flight,
        })
    }

    fn visible_flights(&self, viewer_company_id: &str) -> Vec<VisibleFlight> {
        static FLIGHT_SALT: OnceLock<u64> = OnceLock::new();
        let salt = *FLIGHT_SALT.get_or_init(generate_world_seed);

        self.world
            .in_flight
            .iter()
            .map(|f| {
                let is_mine = f.owner_id == viewer_company_id;
                let size = self
                    .world
                    .companies
                    .get(&f.owner_id)
                    .and_then(|c| c.ships.iter().find(|s| s.id == f.ship_id))
                    .map(|s| s.size)
                    .unwrap_or(ShipSize::Small);
                // SplitMix64 keyed by boot salt, truncated to 53 bits for exact JS `number` representation.
                let mut z = f.ship_id ^ salt ^ f.arrival_tick.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                let key = (z ^ (z >> 31)) & ((1u64 << 53) - 1);

                VisibleFlight {
                    key,
                    is_mine,
                    ship_id: if is_mine { Some(f.ship_id) } else { None },
                    size,
                    from: f.from.clone(),
                    to: f.to.clone(),
                    launch_tick: f.launch_tick,
                    arrival_tick: f.arrival_tick,
                }
            })
            .collect()
    }

    pub fn state_response(&self, company_id: &str) -> StateResponse {
        StateResponse {
            tick: self.world.tick,
            cpi: self.world.cpi,
            paused: self.paused,
            tick_ms: self.tick_ms,
            headless_fast: self.headless_fast,
            conservation_error: self.world.conservation_error(),
            total_minted: from_money_i128(self.world.ledger.expected_circulation()),
            hub_orbit_radius: self.world.hub_orbit_radius,
            hub_orbit_days: self.world.hub_orbit_days,
            hub_orbit_angle: self.world.hub_orbit_angle,
            systems: self.system_summaries(),
            planets: self.planet_summaries(),
            leaderboard: self.leaderboard(),
            market_tickers: self.market_tickers(),
            player_snapshot: self.world.snapshot_for(company_id),
            last_player_output: self.runner.last_player_outputs.get(company_id).cloned(),
            last_rejected: self
                .runner
                .last_tick_feedback
                .get(company_id)
                .map(|f| f.rejected.clone())
                .unwrap_or_default(),
            visible_flights: self.visible_flights(company_id),
        }
    }

    pub fn queue_manual_intent(
        &mut self,
        company_id: String,
        intent: Intent,
    ) -> Result<(), IntentQueueError> {
        if !self.world.companies.contains_key(&company_id) {
            return Err(IntentQueueError::UnknownCompany(company_id));
        }
        let queue = self
            .runner
            .extra_intents
            .entry(company_id.clone())
            .or_default();
        if queue.len() >= MAX_MANUAL_INTENTS_PER_COMPANY {
            return Err(IntentQueueError::QueueFull {
                company_id,
                limit: MAX_MANUAL_INTENTS_PER_COMPANY,
            });
        }
        queue.push(intent);
        Ok(())
    }

    fn build_broadcast(&self, report: &TickReport) -> TickBroadcast {
        TickBroadcast {
            kind: "tick",
            tick: report.tick,
            cpi: report.cpi,
            paused: self.paused,
            tick_ms: self.tick_ms,
            headless_fast: self.headless_fast,
            fills_count: report.fills.len(),
            bankruptcies: report.bankruptcies.clone(),
            rejected_intents: report.rejected_intents,
            conservation_error: self.world.conservation_error(),
            hub_orbit_radius: self.world.hub_orbit_radius,
            hub_orbit_days: self.world.hub_orbit_days,
            hub_orbit_angle: self.world.hub_orbit_angle,
            planets: self.planet_summaries(),
            leaderboard: self.leaderboard(),
            player_outputs: self.runner.last_player_outputs.clone(),
            company_rejections: report.rejected_by_company.clone(),
        }
    }
}

static WORLD_SEED_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn generate_world_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x4D45_5249_4449_414E);
    let seq = WORLD_SEED_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut z = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline]
fn to_money_f(credits: f64) -> i64 {
    meridian_core::to_money(credits)
}

#[inline]
fn from_money_i128(v: i128) -> f64 {
    v as f64 / meridian_core::MONEY_SCALE as f64
}

pub type SharedEngine = Arc<Mutex<GameEngine>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_npc_names_15000_unique_english_nonsense() {
        let data_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..")
            .join("data")
            .join("production.json");
        let cat = ProductionCatalog::load_from_file(&data_path).unwrap();
        let world = World::new_generated(cat, 424242);
        let mut seen = std::collections::HashSet::with_capacity(15_000);
        for seq in 0u64..15_000 {
            let name = GameEngine::generate_npc_name(&world, seq);
            assert!(name.len() >= 4 && name.len() <= 14, "unexpected length: {name}");
            assert!(
                name.chars().all(|c| c.is_ascii_alphabetic()),
                "expected pure English letters, got {name}"
            );
            assert!(seen.insert(name.to_lowercase()), "duplicate NPC name at seq {seq}: {name}");
        }
        assert_eq!(seen.len(), 15_000);
    }
}
