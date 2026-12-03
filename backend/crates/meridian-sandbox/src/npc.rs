//! Heterogeneous, memory-driven NPC market & production policy.
//!
//! Architecture:
//! - Slow innate personality (`NpcStyle` inside `NpcGenome`): preserves behavioral diversity
//!   (conservative vs aggressive, discounter vs high-margin, industrialist vs trader).
//! - Fast living memory (`NpcMemory`): tracks weighted-average inventory `cost_basis`, per-station
//!   subjective `PriceBelief` intervals updated from real fills & missed orders, online profit EMA,
//!   order cooldowns, and chronic building loss counters for active industry switching (`DemolishFacility`).
//! - Backward-compatible `decide_npc_intents(snap, catalog, genome)` wrapper remains intact alongside
//!   `decide_npc_intents_with_memory(snap, catalog, genome, memory)`.

use std::collections::{HashMap, HashSet};

use meridian_core::{
    from_money, price_band_max, to_money, BankOpKind, Intent, ItemRole, OrderSide,
    ProductionCatalog, WorldSnapshot, MAX_ACTIVE_ORDERS_PER_COMPANY, MAX_INTENTS_PER_TICK,
    MAX_ORDER_QTY,
};
use serde::{Deserialize, Serialize};

/// Stable innate personality traits distinguishing NPC archetypes across market regimes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NpcStyle {
    /// [-1.0, 1.0]: conservative liquidity-holder (-1) vs aggressive leverager/expander (+1).
    pub risk_appetite: f64,
    /// [0.65, 1.75]: scales inventory buffer size before glut production shutoff.
    pub hoard_mult: f64,
    /// [-0.12, 0.20]: fast-turnover discounter (-0.12) vs patient high-margin seller (+0.20).
    pub markup_bias: f64,
    /// [-1.0, 1.0]: production-focused (-1) vs interplanetary arbitrageur (+1).
    pub trade_focus: f64,
    /// [0.12, 0.45]: fraction of liquid wealth kept as cash cushion before expanding.
    pub cash_reserve_ratio: f64,
    /// [-0.6, 0.8]: affinity toward civic/planet-supply chains (water, food, clothing, med, life support).
    #[serde(default)]
    pub civic_focus: f64,
    /// [-0.6, 0.8]: affinity toward heavy industry, tech & shipbuilding chains.
    #[serde(default)]
    pub heavy_focus: f64,
    /// [0.0, 1.0]: tendency to act as a market buffer / arbitrage trader buying dips.
    #[serde(default)]
    pub trader_affinity: f64,
}

impl Default for NpcStyle {
    fn default() -> Self {
        Self {
            risk_appetite: 0.0,
            hoard_mult: 1.0,
            markup_bias: 0.04,
            trade_focus: 0.0,
            cash_reserve_ratio: 0.22,
            civic_focus: 0.0,
            heavy_focus: 0.0,
            trader_affinity: 0.25,
        }
    }
}

/// Compact evolvable weights & personality fingerprint for an NPC company.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NpcGenome {
    /// [margin, input_avail, output_stock_ratio, cash_ratio, bias]
    pub prod_w: [f64; 5],
    /// [active_margin, cash_ratio, bias] -> ToggleBuilding threshold
    pub active_w: [f64; 3],
    /// Buy score weights: [spread, ema_fast_dev, ema_slow_dev, inv_ratio, cash_ratio, bias]
    pub buy_w: [f64; 6],
    /// Sell score weights: [spread, ema_fast_dev, ema_slow_dev, inv_ratio, cash_ratio, bias]
    pub sell_w: [f64; 6],
    /// Price offset weights: [ema_fast_dev, spread, inv_ratio, bias]
    pub price_off_w: [f64; 4],
    /// Logistics route+cargo score: [price_diff, avail_ratio, fuel_ratio, bias]
    pub logi_w: [f64; 4],
    /// Ship repair trigger: [durability_norm, repair_stock_ratio, bias]
    pub repair_w: [f64; 3],
    /// Expansion trigger: [cash_ratio, free_slot_ratio, avg_margin, bias]
    pub expand_w: [f64; 4],
    /// Bank op scoring: [cash_ratio, debt_ratio, rate_norm, bias]
    pub bank_w: [f64; 4],
    /// Persistent innate personality archetype (defaults cleanly for legacy DB genomes).
    #[serde(default)]
    pub style: NpcStyle,
}

impl Default for NpcGenome {
    fn default() -> Self {
        Self::from_seed(42)
    }
}

struct SplitMix64(u64);
impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
    fn next_signed(&mut self, scale: f64) -> f64 {
        (self.next_unit() * 2.0 - 1.0) * scale
    }
}

impl NpcGenome {
    pub fn from_seed(seed: u64) -> Self {
        let mut rng = SplitMix64(seed ^ 0xA5A5_5A5A_1234_5678);
        let risk_appetite = rng.next_signed(0.95);
        let hoard_mult = (0.70 + rng.next_unit() * 1.0).clamp(0.65, 1.75);
        let markup_bias = (-0.10 + rng.next_unit() * 0.28).clamp(-0.12, 0.20);
        let trade_focus = rng.next_signed(0.95);
        let cash_reserve_ratio = (0.28 - risk_appetite * 0.12).clamp(0.12, 0.45);
        let niche_roll = rng.next_unit();
        let (civic_focus, heavy_focus, trader_affinity) = if niche_roll < 0.35 {
            (
                (0.35 + rng.next_unit() * 0.45).clamp(-0.6, 0.8),
                (-0.45 + rng.next_unit() * 0.40).clamp(-0.6, 0.8),
                (0.10 + rng.next_unit() * 0.35).clamp(0.0, 1.0),
            )
        } else if niche_roll < 0.70 {
            (
                (-0.45 + rng.next_unit() * 0.40).clamp(-0.6, 0.8),
                (0.35 + rng.next_unit() * 0.45).clamp(-0.6, 0.8),
                (0.10 + rng.next_unit() * 0.35).clamp(0.0, 1.0),
            )
        } else {
            (
                rng.next_signed(0.35).clamp(-0.6, 0.8),
                rng.next_signed(0.35).clamp(-0.6, 0.8),
                (0.55 + rng.next_unit() * 0.45).clamp(0.0, 1.0),
            )
        };
        let mut j = |s: f64| rng.next_signed(s);
        Self {
            prod_w: [
                1.20 + j(0.35),
                0.65 + j(0.30),
                -0.45 + j(0.25),
                0.10 + j(0.20),
                0.15 + j(0.15),
            ],
            active_w: [1.10 + j(0.35), 0.15 + j(0.20), 0.35 + j(0.15)],
            buy_w: [
                0.15 + j(0.25),
                -0.30 + j(0.25),
                -0.25 + j(0.25),
                -0.85 + j(0.30),
                0.45 + j(0.25),
                0.15 + j(0.20),
            ],
            sell_w: [
                0.10 + j(0.25),
                0.25 + j(0.25),
                0.20 + j(0.25),
                0.95 + j(0.30),
                -0.30 + j(0.25),
                0.35 + j(0.20),
            ],
            price_off_w: [0.20 + j(0.25), 0.10 + j(0.20), -0.40 + j(0.25), j(0.12)],
            logi_w: [
                0.95 + j(0.35),
                0.65 + j(0.30),
                -0.35 + j(0.25),
                0.30 + j(0.20),
            ],
            repair_w: [0.85 + j(0.25), 0.40 + j(0.25), 0.10 + j(0.15)],
            expand_w: [
                0.50 + j(0.30),
                0.40 + j(0.25),
                0.85 + j(0.30),
                0.15 + j(0.20),
            ],
            bank_w: [
                0.30 + j(0.25),
                0.60 + j(0.25),
                -0.40 + j(0.25),
                j(0.15),
            ],
            style: NpcStyle {
                risk_appetite,
                hoard_mult,
                markup_bias,
                trade_focus,
                cash_reserve_ratio,
                civic_focus,
                heavy_focus,
                trader_affinity,
            },
        }
    }

    pub fn crossover_mutate(a: &Self, b: &Self, seed: u64, sigma: f64) -> Self {
        let mut rng = SplitMix64(seed ^ 0xDEAD_BEEF_CAFE_0001);
        let mut mix = |va: f64, vb: f64| -> f64 {
            let pick = if rng.next_u64() & 1 == 0 { va } else { vb };
            (pick + rng.next_signed(sigma)).clamp(-4.0, 4.0)
        };
        let mut mix_arr = |aa: &[f64], bb: &[f64], out: &mut [f64]| {
            for i in 0..out.len() {
                out[i] = mix(aa[i], bb[i]);
            }
        };
        let mut child = a.clone();
        mix_arr(&a.prod_w, &b.prod_w, &mut child.prod_w);
        mix_arr(&a.active_w, &b.active_w, &mut child.active_w);
        mix_arr(&a.buy_w, &b.buy_w, &mut child.buy_w);
        mix_arr(&a.sell_w, &b.sell_w, &mut child.sell_w);
        mix_arr(&a.price_off_w, &b.price_off_w, &mut child.price_off_w);
        mix_arr(&a.logi_w, &b.logi_w, &mut child.logi_w);
        mix_arr(&a.repair_w, &b.repair_w, &mut child.repair_w);
        mix_arr(&a.expand_w, &b.expand_w, &mut child.expand_w);
        mix_arr(&a.bank_w, &b.bank_w, &mut child.bank_w);
        child.style = NpcStyle {
            risk_appetite: mix(a.style.risk_appetite, b.style.risk_appetite).clamp(-1.0, 1.0),
            hoard_mult: mix(a.style.hoard_mult, b.style.hoard_mult).clamp(0.65, 1.75),
            markup_bias: mix(a.style.markup_bias, b.style.markup_bias).clamp(-0.12, 0.20),
            trade_focus: mix(a.style.trade_focus, b.style.trade_focus).clamp(-1.0, 1.0),
            cash_reserve_ratio: mix(a.style.cash_reserve_ratio, b.style.cash_reserve_ratio)
                .clamp(0.12, 0.45),
            civic_focus: mix(a.style.civic_focus, b.style.civic_focus).clamp(-0.6, 0.8),
            heavy_focus: mix(a.style.heavy_focus, b.style.heavy_focus).clamp(-0.6, 0.8),
            trader_affinity: mix(a.style.trader_affinity, b.style.trader_affinity).clamp(0.0, 1.0),
        };
        child
    }

    /// Quantized personality quadrant key used for diverse niche preservation in evolution.
    pub fn niche_bucket(&self) -> (u8, u8) {
        let risk_bin = if self.style.risk_appetite < -0.25 {
            0
        } else if self.style.risk_appetite > 0.25 {
            2
        } else {
            1
        };
        let trade_bin = if self.style.trade_focus < -0.25 {
            0
        } else if self.style.trade_focus > 0.25 {
            2
        } else {
            1
        };
        (risk_bin, trade_bin)
    }
}

/// Subjective price belief interval + adaptive trading margin per `(station, item)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceBelief {
    pub low: f64,
    pub high: f64,
    pub confidence: f64,
    pub ask_margin: f64,
    pub bid_margin: f64,
    pub last_update_tick: u64,
}

impl PriceBelief {
    pub fn new(anchor: f64, tick: u64) -> Self {
        let a = anchor.max(0.05);
        Self {
            low: a * 0.78,
            high: a * 1.25,
            confidence: 0.25,
            ask_margin: 0.10,
            bid_margin: 0.02,
            last_update_tick: tick,
        }
    }

    pub fn mid(&self) -> f64 {
        ((self.low + self.high) * 0.5).max(0.02)
    }
}

/// ~100-tick rolling strategic context diagnosing company bottlenecks without hard freezes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StrategicContext {
    pub stalled_rate_ema: f64,
    pub fleet_busy_ema: f64,
    pub ground_backlog_ema: f64,
    pub land_util_ema: f64,
    pub sample_ticks: u32,
}

impl StrategicContext {
    #[inline]
    pub fn shipping_pressure(&self) -> f64 {
        (self.fleet_busy_ema * 0.60 + (self.ground_backlog_ema / 300.0).min(1.0) * 0.40)
            .clamp(0.0, 1.0)
    }

    #[inline]
    pub fn input_pressure(&self) -> f64 {
        self.stalled_rate_ema.clamp(0.0, 1.0)
    }

    #[inline]
    pub fn capacity_pressure(&self) -> f64 {
        ((1.0 - self.stalled_rate_ema) * self.land_util_ema).clamp(0.0, 1.0)
    }
}

/// Asynchronous per-NPC reinforcement-learning evolution state (500..=1500t period, no peer imitation).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvoState {
    pub next_evo_tick: u64,
    pub evo_last_tick: u64,
    pub evo_baseline_worth: f64,
    pub evo_reward_ema: f64,
    pub evo_group: u8,
    pub evo_delta: Vec<f64>,
    pub rng_state: u64,
}

/// Persistent build blueprint so an NPC can procure multi-material `build_cost` over multiple ticks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedBuild {
    pub plot_id: u64,
    pub building_type: String,
    pub started_tick: u64,
}

/// Private per-NPC persistent memory updated from real trade fills, production costs, and net cash flow.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NpcMemory {
    /// Weighted-average unit cost basis per item (credits).
    pub cost_basis: HashMap<String, f64>,
    /// Subjective price beliefs keyed by `"{station_id}|{item_id}"`.
    pub beliefs: HashMap<String, PriceBelief>,
    /// Last tick an order for `"{station_id}|{item_id}"` was cancelled/replaced (anti-thrash cooldown).
    pub order_cooldown_tick: HashMap<String, u64>,
    /// Consecutive ticks each building stayed unprofitable or glutted (`building_id -> ticks`).
    pub building_loss_ticks: HashMap<u64, u32>,
    /// Online adaptation telemetry.
    pub prev_net_liquid: f64,
    pub has_prev_net_liquid: bool,
    pub last_adapt_tick: u64,
    pub profit_ema: f64,
    pub online_margin_adj: f64,
    pub online_risk_adj: f64,
    /// ~100-tick rolling strategic context.
    #[serde(default)]
    pub strategic: StrategicContext,
    /// Short-term per-ship task state.
    #[serde(default)]
    pub ship_tasks: HashMap<u64, crate::npc_fleet::ShipTask>,
    /// Short-term soft recipe switch timestamps (`building_id -> tick`).
    #[serde(default)]
    pub last_recipe_tick: HashMap<u64, u64>,
    /// Per-NPC self-evolved genome (initialized from assigned genome).
    #[serde(default)]
    pub active_genome: Option<NpcGenome>,
    /// Asynchronous 500..=1500t RL self-evolution state.
    #[serde(default)]
    pub evo: EvoState,
    /// Target factory blueprint currently being procured.
    #[serde(default)]
    pub planned_build: Option<PlannedBuild>,
}

fn belief_key(station_id: &str, item_id: &str) -> String {
    format!("{station_id}|{item_id}")
}

impl NpcMemory {
    pub fn record_fill(
        &mut self,
        tick: u64,
        station_id: &str,
        item_id: &str,
        is_buy: bool,
        qty: u32,
        unit_price: f64,
        inv_before: u32,
    ) {
        if qty == 0 || !unit_price.is_finite() || unit_price <= 0.0 {
            return;
        }
        if is_buy {
            let prev_cost = self.cost_basis.get(item_id).copied().unwrap_or(unit_price);
            let prev_w = (inv_before as f64).min(200.0).max(0.0);
            let add_w = qty as f64;
            let blended = (prev_cost * prev_w + unit_price * add_w) / (prev_w + add_w).max(1.0);
            self.cost_basis.insert(item_id.to_string(), blended.max(0.01));
        }

        let key = belief_key(station_id, item_id);
        let b = self
            .beliefs
            .entry(key)
            .or_insert_with(|| PriceBelief::new(unit_price, tick));
        let mid = b.mid();
        let new_mid = mid * 0.65 + unit_price * 0.35;
        b.confidence = (b.confidence + 0.14).clamp(0.05, 1.0);
        let half_width = (new_mid * (0.35 * (1.0 - b.confidence * 0.75))).max(new_mid * 0.05);
        b.low = (new_mid - half_width).max(0.01);
        b.high = (new_mid + half_width).max(b.low * 1.04);
        if is_buy {
            // Trade succeeded as buyer -> gently tighten bid margin toward equilibrium
            b.bid_margin = (b.bid_margin * 0.85 - 0.015).clamp(-0.28, 3.5);
        } else {
            // Trade succeeded as seller -> probe slightly firmer margin next time
            b.ask_margin = (b.ask_margin + 0.020).clamp(-0.35, 0.65);
        }
        b.last_update_tick = tick;
    }

    pub fn update_production_cost(&mut self, item_id: &str, unit_cost: f64) {
        if !unit_cost.is_finite() || unit_cost <= 0.0 {
            return;
        }
        let next = match self.cost_basis.get(item_id) {
            Some(&prev) => prev * 0.70 + unit_cost * 0.30,
            None => unit_cost,
        };
        self.cost_basis.insert(item_id.to_string(), next.max(0.01));
    }

    pub fn on_order_missed(
        &mut self,
        tick: u64,
        station_id: &str,
        item_id: &str,
        is_buy: bool,
        mkt_anchor: f64,
        desperation: f64,
    ) {
        let key = belief_key(station_id, item_id);
        let b = self
            .beliefs
            .entry(key)
            .or_insert_with(|| PriceBelief::new(mkt_anchor, tick));
        b.confidence = (b.confidence * 0.84).max(0.05);
        let center = (b.mid() * 0.65 + mkt_anchor.max(0.02) * 0.35).max(0.02);
        let half = (center * (0.38 * (1.0 - b.confidence * 0.55))).max(center * 0.08);
        b.low = (center - half).max(0.01);
        b.high = (center + half).max(b.low * 1.06);
        if is_buy {
            // Stockout / unfilled bid -> climb progressively toward downstream WTP
            b.bid_margin = (b.bid_margin + 0.14).clamp(-0.28, 4.0);
        } else {
            b.ask_margin = (b.ask_margin - (0.045 + 0.06 * desperation)).clamp(-0.35, 0.65);
        }
        b.last_update_tick = tick;
    }

    pub fn observe_financials(&mut self, tick: u64, net_liquid: f64, cpi: f64) {
        if !self.has_prev_net_liquid {
            self.prev_net_liquid = net_liquid;
            self.has_prev_net_liquid = true;
            self.last_adapt_tick = tick;
            return;
        }
        if tick.saturating_sub(self.last_adapt_tick) < 24 {
            return;
        }
        let delta = net_liquid - self.prev_net_liquid;
        self.prev_net_liquid = net_liquid;
        self.last_adapt_tick = tick;
        self.profit_ema = self.profit_ema * 0.78 + delta * 0.22;

        let c = cpi.max(0.25);
        if self.profit_ema < -20.0 * c {
            // Losing cash -> trim profit target slightly to clear stock & tighten expansion risk
            self.online_margin_adj = (self.online_margin_adj - 0.018).clamp(-0.18, 0.12);
            self.online_risk_adj = (self.online_risk_adj - 0.06).clamp(-0.45, 0.25);
        } else if self.profit_ema > 30.0 * c {
            self.online_margin_adj = (self.online_margin_adj + 0.010).clamp(-0.18, 0.12);
            self.online_risk_adj = (self.online_risk_adj + 0.03).clamp(-0.45, 0.25);
        } else {
            self.online_margin_adj *= 0.96;
            self.online_risk_adj *= 0.96;
        }
    }

    /// Update ~100-tick strategic context EMAs and run asynchronous 500..=1500t RL self-evolution.
    pub fn observe_strategic_and_evolve(
        &mut self,
        snap: &WorldSnapshot,
        catalog: &ProductionCatalog,
        base_genome: &NpcGenome,
    ) {
        // 1. Update ~100-tick rolling strategic EMAs (alpha = 0.02 -> ~98t horizon)
        const ALPHA: f64 = 0.02;
        let bld_total = snap.company.buildings.len();
        let bld_stalled = snap
            .company
            .buildings
            .iter()
            .filter(|b| !b.active || b.idle_ticks > 0)
            .count();
        let stalled_now = if bld_total > 0 {
            bld_stalled as f64 / bld_total as f64
        } else {
            0.0
        };
        let ship_total = snap.company.ships.len();
        let ship_busy = snap.company.ships.iter().filter(|s| s.is_busy).count();
        let busy_now = if ship_total > 0 {
            ship_busy as f64 / ship_total as f64
        } else {
            1.0
        };
        let home_backlog = snap
            .planets
            .get(&snap.company.home_planet_id)
            .map(|p| p.ground_storage_used as f64)
            .unwrap_or(0.0);
        let total_slots: u32 = snap.company.plots.iter().map(|p| p.capacity).sum();
        let used_slots: u32 = snap.company.plots.iter().map(|p| p.used_slots).sum();
        let land_now = if total_slots > 0 {
            used_slots as f64 / total_slots as f64
        } else {
            1.0
        };

        if self.strategic.sample_ticks == 0 {
            self.strategic.stalled_rate_ema = stalled_now;
            self.strategic.fleet_busy_ema = busy_now;
            self.strategic.ground_backlog_ema = home_backlog;
            self.strategic.land_util_ema = land_now;
        } else {
            self.strategic.stalled_rate_ema =
                self.strategic.stalled_rate_ema * (1.0 - ALPHA) + stalled_now * ALPHA;
            self.strategic.fleet_busy_ema =
                self.strategic.fleet_busy_ema * (1.0 - ALPHA) + busy_now * ALPHA;
            self.strategic.ground_backlog_ema =
                self.strategic.ground_backlog_ema * (1.0 - ALPHA) + home_backlog * ALPHA;
            self.strategic.land_util_ema =
                self.strategic.land_util_ema * (1.0 - ALPHA) + land_now * ALPHA;
        }
        self.strategic.sample_ticks = self.strategic.sample_ticks.saturating_add(1);

        // 2. Estimate total net worth (liquid + land + buildings + ships + inventory) for delayed-reward RL
        let cpi = snap.cpi.max(0.25);
        let mut net_worth = from_money(snap.company.cash + snap.company.savings - snap.company.debt);
        net_worth += (snap.company.plots.len() as f64) * 800.0 * cpi;
        for b in &snap.company.buildings {
            if let Some(bd) = catalog.buildings.get(&b.building_type) {
                for q in &bd.build_cost {
                    let rp = catalog.items.get(&q.item).map(|i| i.ref_price).unwrap_or(1.0);
                    net_worth += (q.qty as f64) * rp * cpi * 0.7;
                }
            }
        }
        for s in &snap.company.ships {
            let ship_item = match s.size {
                meridian_core::ShipSize::Small => "ship_small",
                meridian_core::ShipSize::Medium => "ship_medium",
                meridian_core::ShipSize::Large => "ship_large",
            };
            let sp = catalog
                .items
                .get(ship_item)
                .map(|i| i.ref_price * cpi)
                .unwrap_or(580.0 * cpi);
            net_worth += sp * 0.85;
        }
        for p in snap.planets.values() {
            for (it, &q) in &p.ground_store {
                if !catalog.is_instant_item(it) {
                    let rp = catalog.items.get(it).map(|i| i.ref_price * cpi).unwrap_or(1.0);
                    net_worth += (q as f64) * rp * 0.6;
                }
            }
        }
        for st in snap.company.station_stores.values() {
            for (it, &q) in st {
                if !catalog.is_instant_item(it) {
                    let rp = catalog.items.get(it).map(|i| i.ref_price * cpi).unwrap_or(1.0);
                    net_worth += (q as f64) * rp * 0.7;
                }
            }
        }

        // Initialize active_genome & asynchronous 500..=1500t RL schedule
        if self.active_genome.is_none() {
            self.active_genome = Some(base_genome.clone());
        }
        if self.evo.next_evo_tick == 0 {
            let mut h = 0x9E37_79B9_7F4A_7C15u64 ^ snap.tick;
            for b in snap.company.id.as_bytes() {
                h = h.wrapping_mul(0x100000001b3).wrapping_add(*b as u64);
            }
            let mut rng = SplitMix64(h);
            let period = 500 + (rng.next_u64() % 1001);
            self.evo.rng_state = rng.next_u64();
            self.evo.evo_last_tick = snap.tick;
            self.evo.next_evo_tick = snap.tick.saturating_add(period);
            self.evo.evo_baseline_worth = net_worth;
            return;
        }

        if snap.tick < self.evo.next_evo_tick {
            return;
        }

        let elapsed = snap.tick.saturating_sub(self.evo.evo_last_tick).max(1) as f64;
        let reward = (net_worth - self.evo.evo_baseline_worth) / elapsed;
        let Some(ref mut g) = self.active_genome else {
            return;
        };

        // Evaluate previous trial perturbation
        if !self.evo.evo_delta.is_empty() {
            let improved = reward > self.evo.evo_reward_ema;
            if improved {
                self.evo.evo_reward_ema = self.evo.evo_reward_ema * 0.70 + reward * 0.30;
            } else {
                // Revert trial perturbation and nudge slightly in opposite direction
                apply_genome_delta(g, self.evo.evo_group, &self.evo.evo_delta, -1.35);
                self.evo.evo_reward_ema = self.evo.evo_reward_ema * 0.80 + reward * 0.20;
            }
        } else {
            self.evo.evo_reward_ema = reward;
        }

        // Pick next sub-vector & generate small exploratory perturbation
        let mut rng = SplitMix64(self.evo.rng_state ^ snap.tick);
        self.evo.evo_group = (rng.next_u64() % 4) as u8;
        let dim = match self.evo.evo_group {
            0 => g.prod_w.len() + g.active_w.len(),
            1 => g.buy_w.len() + g.sell_w.len() + g.price_off_w.len(),
            2 => g.logi_w.len(),
            _ => g.expand_w.len() + g.bank_w.len(),
        };
        let mut delta = Vec::with_capacity(dim);
        for _ in 0..dim {
            delta.push(rng.next_signed(0.12));
        }
        apply_genome_delta(g, self.evo.evo_group, &delta, 1.0);
        self.evo.evo_delta = delta;
        self.evo.evo_baseline_worth = net_worth;
        self.evo.evo_last_tick = snap.tick;
        let period = 500 + (rng.next_u64() % 1001);
        self.evo.next_evo_tick = snap.tick.saturating_add(period);
        self.evo.rng_state = rng.next_u64();
    }
}

fn apply_genome_delta(g: &mut NpcGenome, group: u8, delta: &[f64], scale: f64) {
    let apply = |slice: &mut [f64], offset: usize| -> usize {
        for (i, w) in slice.iter_mut().enumerate() {
            if let Some(&d) = delta.get(offset + i) {
                *w = (*w + d * scale).clamp(-4.0, 4.0);
            }
        }
        offset + slice.len()
    };
    match group {
        0 => {
            let o = apply(&mut g.prod_w, 0);
            let _ = apply(&mut g.active_w, o);
        }
        1 => {
            let o = apply(&mut g.buy_w, 0);
            let o = apply(&mut g.sell_w, o);
            let _ = apply(&mut g.price_off_w, o);
        }
        2 => {
            let _ = apply(&mut g.logi_w, 0);
        }
        _ => {
            let o = apply(&mut g.expand_w, 0);
            let _ = apply(&mut g.bank_w, o);
        }
    }
}

#[inline]
pub(crate) fn dot(w: &[f64], x: &[f64]) -> f64 {
    w.iter().zip(x.iter()).map(|(wi, xi)| wi * xi).sum()
}

/// Stateless backward-compatible entry point (wraps `decide_npc_intents_with_memory`).
pub fn decide_npc_intents(
    snap: &WorldSnapshot,
    catalog: &ProductionCatalog,
    genome: &NpcGenome,
) -> Vec<Intent> {
    let mut scratch = NpcMemory::default();
    decide_npc_intents_with_memory(snap, catalog, genome, &mut scratch)
}

/// Produce up to `MAX_INTENTS_PER_TICK` Intents for an NPC from `WorldSnapshot` + `NpcGenome` + `NpcMemory`.
pub fn decide_npc_intents_with_memory(
    snap: &WorldSnapshot,
    catalog: &ProductionCatalog,
    genome: &NpcGenome,
    mem: &mut NpcMemory,
) -> Vec<Intent> {
    const ORDER_COOLDOWN_TICKS: u64 = 36;
    const MISSED_REVIEW_AGE: u64 = 48;

    let mut intents = Vec::new();
    let cpi = snap.cpi.max(0.25);
    let home_pid = &snap.company.home_planet_id;
    let home_sid = format!("ST:{home_pid}");
    let home_hub = snap.home_hub_id().to_string();
    let cash_f = from_money(snap.company.cash).max(0.0);
    let savings_f = from_money(snap.company.savings).max(0.0);
    let debt_f = from_money(snap.company.debt).max(0.0);
    let net_liquid_f = cash_f + savings_f - debt_f;
    mem.observe_financials(snap.tick, net_liquid_f, cpi);
    mem.observe_strategic_and_evolve(snap, catalog, genome);
    let evolved_genome = mem.active_genome.clone().unwrap_or_else(|| genome.clone());
    let genome = &evolved_genome;
    let shipping_pressure = mem.strategic.shipping_pressure();

    // Prune loss counters & short-term locks for demolished/packed entities
    let live_bids: HashSet<u64> = snap.company.buildings.iter().map(|b| b.id).collect();
    mem.building_loss_ticks.retain(|bid, _| live_bids.contains(bid));
    mem.last_recipe_tick.retain(|bid, _| live_bids.contains(bid));
    let live_sids: HashSet<u64> = snap.company.ships.iter().map(|s| s.id).collect();
    mem.ship_tasks.retain(|sid, _| live_sids.contains(sid));

    let eff_risk = (genome.style.risk_appetite + mem.online_risk_adj).clamp(-1.0, 1.0);
    let eff_hoard = genome.style.hoard_mult.clamp(0.65, 1.75);
    let eff_markup = (genome.style.markup_bias + mem.online_margin_adj).clamp(-0.20, 0.25);
    let safety_cash_floor = ((180.0 + snap.company.buildings.len() as f64 * 45.0) * cpi)
        .max(net_liquid_f.max(0.0) * genome.style.cash_reserve_ratio);
    let cash_desperation = if cash_f < safety_cash_floor * 0.55 {
        1.0 - (cash_f / (safety_cash_floor * 0.55).max(1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let scale_cash = (cash_f / (1000.0 * cpi)).clamp(0.0, 2.0);
    let debt_ratio = (debt_f / (cash_f + savings_f + 500.0 * cpi)).clamp(0.0, 4.0);

    let ref_item_price = |item_id: &str| -> f64 {
        catalog
            .items
            .get(item_id)
            .map(|i| i.ref_price * cpi)
            .unwrap_or(1.0)
            .max(0.05)
    };

    let est_input_cost = |station: &str, item_id: &str| -> f64 {
        let ref_p = ref_item_price(item_id);
        if let Some(q) = snap.quotes.get(station).and_then(|m| m.get(item_id)) {
            let raw = if let Some(ask) = q.best_ask {
                from_money(ask)
            } else {
                from_money(q.last_price)
            };
            return raw.clamp(0.01, ref_p * 6.0);
        }
        ref_p
    };

    // System habitable/planet stations for cross-planet sales discovery
    let home_sys = snap
        .planets
        .get(home_pid)
        .map(|p| p.system_id.clone())
        .unwrap_or_else(|| "S1".to_string());
    let mut system_planet_stations: Vec<String> = snap
        .planets
        .values()
        .filter(|p| p.system_id == home_sys)
        .map(|p| p.station_id.clone())
        .collect();
    system_planet_stations.sort();

    let mut items_with_demand: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for p in snap.planets.values() {
        for (it, &q) in p.demands.iter() {
            if q > 0 {
                items_with_demand.insert(it.as_str());
            }
        }
    }

    // Estimate realistic realizable sale price at `station` OR directly reachable planet stations
    let est_output_value = |station: &str, item_id: &str| -> f64 {
        let q_opt = snap.quotes.get(station).and_then(|m| m.get(item_id));
        let ref_p = ref_item_price(item_id);
        let last_p = q_opt
            .map(|q| from_money(q.last_price))
            .unwrap_or(ref_p)
            .max(0.01);
        let mut val = last_p.min(ref_p * 6.0);
        let mut has_any_bid = false;
        if let Some(q) = q_opt {
            if let Some(bb) = q.best_bid {
                has_any_bid = true;
                let bb_f = from_money(bb);
                val = val.max(bb_f.min(ref_p * 6.0).min(last_p * 2.5));
            }
        }
        if !catalog.is_instant_item(item_id) {
            for p_sid in &system_planet_stations {
                if p_sid == station {
                    continue;
                }
                if let Some(pq) = snap.quotes.get(p_sid).and_then(|m| m.get(item_id)) {
                    if let Some(pbb) = pq.best_bid {
                        has_any_bid = true;
                        let pbb_f = from_money(pbb);
                        let p_last = from_money(pq.last_price).max(ref_p);
                        val = val.max(pbb_f.min(ref_p * 8.0).min(p_last * 2.5) * 0.85);
                    }
                }
            }
            if let Some(hq) = snap.quotes.get(home_hub.as_str()).and_then(|m| m.get(item_id)) {
                if let Some(hbb) = hq.best_bid {
                    has_any_bid = true;
                    let h_last = from_money(hq.last_price).max(ref_p);
                    val = val.max(from_money(hbb).min(ref_p * 8.0).min(h_last * 2.5) * 0.88);
                }
            }
        }
        let has_planet_demand = items_with_demand.contains(item_id);
        let has_ask_oversupply = q_opt.is_some_and(|q| q.best_ask.is_some()) && !has_any_bid;
        if has_planet_demand && q_opt.is_some_and(|q| q.best_ask.is_none()) {
            val = val.max(ref_p * 1.8);
        } else if !has_any_bid && !has_planet_demand && has_ask_oversupply {
            val *= 0.60;
        }
        val.max(0.01)
    };

    let fuel_item = catalog.fuel_item.as_deref();
    let repair_item = catalog.repair_item.as_deref();

    let company_fuel: u32 = fuel_item
        .map(|fit| {
            let g: u32 = snap
                .planets
                .values()
                .filter_map(|p| p.ground_store.get(fit))
                .sum();
            let s: u32 = snap
                .company
                .station_stores
                .values()
                .filter_map(|m| m.get(fit))
                .sum();
            g + s
        })
        .unwrap_or(24);

    // Sum total company inventory of an item across ground & all stations
    let company_total_stock = |item_id: &str| -> u32 {
        let g: u32 = snap
            .planets
            .values()
            .filter_map(|p| p.ground_store.get(item_id))
            .sum();
        let s: u32 = snap
            .company
            .station_stores
            .values()
            .filter_map(|m| m.get(item_id))
            .sum();
        g + s
    };

    // Detect if ANY reachable market has an active Bid for `item_id`
    let has_active_market_bid = |station: &str, item_id: &str| -> bool {
        if snap
            .quotes
            .get(station)
            .and_then(|m| m.get(item_id))
            .and_then(|q| q.best_bid)
            .is_some()
        {
            return true;
        }
        if !catalog.is_instant_item(item_id) {
            if system_planet_stations.iter().any(|ps| {
                snap.quotes
                    .get(ps)
                    .and_then(|m| m.get(item_id))
                    .and_then(|q| q.best_bid)
                    .is_some()
            }) {
                return true;
            }
            if snap
                .quotes
                .get(home_hub.as_str())
                .and_then(|m| m.get(item_id))
                .and_then(|q| q.best_bid)
                .is_some()
            {
                return true;
            }
        }
        false
    };

    // Downstream value propagation: compute internal shadow prices across 2 recipe hops
    let mut internal_values: HashMap<String, f64> = HashMap::with_capacity(catalog.items.len());
    for it_id in catalog.items.keys() {
        internal_values.insert(it_id.clone(), est_output_value(&home_sid, it_id));
    }
    for _pass in 0..2 {
        for r in catalog.recipes.values() {
            if r.inputs.is_empty() {
                continue;
            }
            let out_v: f64 = r
                .outputs
                .iter()
                .filter(|o| o.item != "waste")
                .map(|o| {
                    (o.qty as f64)
                        * internal_values
                            .get(&o.item)
                            .copied()
                            .unwrap_or_else(|| ref_item_price(&o.item))
                })
                .sum();
            let non_input_cost = r.labor_cost * cpi
                + (r.power_cost as f64)
                    * internal_values.get("power").copied().unwrap_or(1.5 * cpi);
            let net_for_inputs = (out_v - non_input_cost).max(0.0);
            if net_for_inputs <= 0.0 {
                continue;
            }
            let total_in_qty: f64 = r
                .inputs
                .iter()
                .filter(|i| i.item != "waste")
                .map(|i| i.qty as f64)
                .sum();
            if total_in_qty <= 0.0 {
                continue;
            }
            // Share 55% of downstream margin back to upstream inputs so upstream doesn't shut down
            let implied_per_unit = (net_for_inputs / total_in_qty) * 0.55;
            for inp in &r.inputs {
                if inp.item == "waste" {
                    continue;
                }
                let rp = ref_item_price(&inp.item);
                let cur = internal_values.get(&inp.item).copied().unwrap_or(rp);
                let capped = implied_per_unit.min(rp * 4.0);
                if capped > cur {
                    internal_values.insert(inp.item.clone(), capped);
                }
            }
        }
    }

    // Leader Strategic Layer: self-production costs, reachable inputs & multi-facility portfolio hints
    let mut self_producible_items: HashSet<String> = HashSet::new();
    for bld in &snap.company.buildings {
        if let Some(rids) = catalog.recipes_by_building.get(&bld.building_type) {
            for rid in rids {
                if let Some(r) = catalog.recipes.get(rid) {
                    if r.enabled {
                        for out in &r.outputs {
                            if out.item != "waste" {
                                self_producible_items.insert(out.item.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    let mut self_prod_cost: HashMap<String, f64> = HashMap::new();
    for _pass in 0..2 {
        for bld in &snap.company.buildings {
            let b_sid = format!("ST:{}", bld.planet_id);
            let Some(rids) = catalog.recipes_by_building.get(&bld.building_type) else {
                continue;
            };
            for rid in rids {
                let Some(r) = catalog.recipes.get(rid) else {
                    continue;
                };
                if !r.enabled || r.outputs.is_empty() {
                    continue;
                }
                let mut cost = r.labor_cost * cpi;
                if r.power_cost > 0 {
                    let pc = self_prod_cost
                        .get("power")
                        .copied()
                        .unwrap_or_else(|| est_input_cost(&b_sid, "power"));
                    cost += (r.power_cost as f64) * pc;
                }
                for inp in &r.inputs {
                    if inp.item == "waste" {
                        continue;
                    }
                    let ic = self_prod_cost
                        .get(&inp.item)
                        .copied()
                        .unwrap_or_else(|| est_input_cost(&b_sid, &inp.item));
                    cost += (inp.qty as f64) * ic;
                }
                let tot_out: f64 = r
                    .outputs
                    .iter()
                    .filter(|o| o.item != "waste")
                    .map(|o| o.qty as f64 * bld.efficiency)
                    .sum();
                if tot_out <= 0.0 {
                    continue;
                }
                let unit_c = (cost / tot_out).max(0.01);
                for out in &r.outputs {
                    if out.item != "waste" {
                        self_prod_cost
                            .entry(out.item.clone())
                            .and_modify(|e| {
                                if unit_c < *e {
                                    *e = unit_c;
                                }
                            })
                            .or_insert(unit_c);
                    }
                }
            }
        }
    }

    let mut leader_recipe_hints: HashMap<u64, String> = HashMap::new();
    {
        let mut by_type: HashMap<&str, Vec<&meridian_core::snapshot::BuildingView>> = HashMap::new();
        for bld in &snap.company.buildings {
            by_type.entry(bld.building_type.as_str()).or_default().push(bld);
        }
        for (btype, mut blds) in by_type {
            blds.sort_by_key(|b| b.id);
            let Some(rids) = catalog.recipes_by_building.get(btype) else {
                continue;
            };
            let b_sid = format!("ST:{}", blds[0].planet_id);
            let mut ranked_recipes: Vec<(String, f64)> = Vec::new();
            for rid in rids {
                let Some(r) = catalog.recipes.get(rid) else {
                    continue;
                };
                if !r.enabled {
                    continue;
                }
                let reachable = r.inputs.iter().all(|inp| {
                    if catalog
                        .items
                        .get(&inp.item)
                        .is_some_and(|it| it.role == meridian_core::schema::ItemRole::Byproduct)
                    {
                        return true;
                    }
                    let is_inst = catalog.is_instant_item(&inp.item);
                    let mkt = snap
                        .quotes
                        .get(&b_sid)
                        .and_then(|m| m.get(&inp.item))
                        .and_then(|q| q.best_ask)
                        .is_some()
                        || (!is_inst
                            && snap
                                .quotes
                                .get(home_hub.as_str())
                                .and_then(|m| m.get(&inp.item))
                                .and_then(|q| q.best_ask)
                                .is_some());
                    self_producible_items.contains(&inp.item) || mkt
                });
                if !reachable {
                    continue;
                }
                let mut in_c = r.labor_cost * cpi;
                if r.power_cost > 0 {
                    let pc = self_prod_cost
                        .get("power")
                        .copied()
                        .unwrap_or_else(|| est_input_cost(&b_sid, "power"));
                    in_c += (r.power_cost as f64) * pc;
                }
                for inp in &r.inputs {
                    if inp.item == "waste" {
                        continue;
                    }
                    let ic = self_prod_cost
                        .get(&inp.item)
                        .copied()
                        .unwrap_or_else(|| est_input_cost(&b_sid, &inp.item));
                    in_c += (inp.qty as f64) * ic;
                }
                let out_v: f64 = r
                    .outputs
                    .iter()
                    .filter(|o| o.item != "waste")
                    .map(|o| {
                        let iv = internal_values
                            .get(&o.item)
                            .copied()
                            .unwrap_or_else(|| ref_item_price(&o.item));
                        (o.qty as f64) * iv
                    })
                    .sum();
                let ideal_margin = ((out_v - in_c) / in_c.max(1.0)).clamp(-1.0, 4.0);
                if ideal_margin > 0.02 {
                    ranked_recipes.push((rid.clone(), ideal_margin));
                }
            }
            ranked_recipes.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            if !ranked_recipes.is_empty() {
                for (idx, bld) in blds.into_iter().enumerate() {
                    let pick_idx = idx % ranked_recipes.len().min(3);
                    leader_recipe_hints.insert(bld.id, ranked_recipes[pick_idx].0.clone());
                }
            }
        }
    }

    // 1. Production Head + Glut Circuit Breaker + Active Industry Switching (DemolishFacility)
    let mut avg_margin_sum = 0.0;
    let mut avg_margin_cnt = 0usize;
    let mut needed_items: HashMap<String, u32> = HashMap::new();
    let mut est_ground_consumed: HashMap<(String, String), u32> = HashMap::new();
    let mut est_wages_this_tick = 0.0f64;
    let mut produced_items: HashSet<String> = HashSet::new();
    let mut item_max_willing_pay: HashMap<String, f64> = HashMap::new();
    let mut demolish_candidate: Option<(u64, u64)> = None; // (plot_id, building_id)

    let active_site_plots: HashSet<u64> = snap.company.sites.iter().map(|s| s.plot_id).collect();
    let mut building_counts_by_type: HashMap<&str, usize> = HashMap::new();
    for b in &snap.company.buildings {
        *building_counts_by_type.entry(b.building_type.as_str()).or_insert(0) += 1;
    }

    for bld in &snap.company.buildings {
        let Some(valid_recipes) = catalog.recipes_by_building.get(&bld.building_type) else {
            continue;
        };
        let b_sid = format!("ST:{}", bld.planet_id);
        let p_ground = snap.planets.get(&bld.planet_id).map(|p| &p.ground_store);
        let p_st = snap.company.station_stores.get(&b_sid);
        let hub_st = snap.company.station_stores.get(home_hub.as_str());

        let mut best_rid: Option<&str> = None;
        let mut best_score = f64::NEG_INFINITY;
        let mut best_margin = 0.0;
        let mut best_missing_inputs = 0usize;
        let mut best_all_glutted = false;
        let mut best_unit_costs: Vec<(String, f64)> = Vec::new();

        for rid in valid_recipes {
            let Some(r) = catalog.recipes.get(rid) else {
                continue;
            };
            if !r.enabled {
                continue;
            }
            let mut in_cost = r.labor_cost * cpi;
            if r.power_cost > 0 {
                in_cost += r.power_cost as f64 * est_input_cost(&b_sid, "power");
            }
            let mut min_cov = 1.0f64;
            let mut unreachable_missing = 0usize;
            let mut reachable_missing = 0usize;
            for inp in &r.inputs {
                let mkt_in = mem
                    .cost_basis
                    .get(&inp.item)
                    .copied()
                    .filter(|&c| c > 0.0)
                    .unwrap_or_else(|| est_input_cost(&b_sid, &inp.item));
                let unit_in = match self_prod_cost.get(&inp.item) {
                    Some(&sc) if sc < mkt_in => sc * 0.75 + mkt_in * 0.25,
                    _ => mkt_in,
                };
                in_cost += inp.qty as f64 * unit_in;
                if catalog
                    .items
                    .get(&inp.item)
                    .is_some_and(|it| it.role == meridian_core::schema::ItemRole::Byproduct)
                {
                    let own_w = p_ground.and_then(|g| g.get(&inp.item)).copied().unwrap_or(0);
                    let city_w = snap
                        .planets
                        .get(&bld.planet_id)
                        .map(|p| {
                            let b = p.byproduct_backlog.get(&inp.item).copied().unwrap_or(0);
                            if inp.item == "waste" { b.max(p.waste_backlog) } else { b }
                        })
                        .unwrap_or(0);
                    if own_w + city_w < inp.qty {
                        unreachable_missing += 1;
                        min_cov = 0.0;
                    } else {
                        min_cov = min_cov.min(
                            ((own_w + city_w) as f64 / (inp.qty.max(1) as f64 * 2.0)).clamp(0.2, 1.0),
                        );
                    }
                    continue;
                }
                let is_inp_instant = catalog.is_instant_item(&inp.item);
                let have_g = p_ground.and_then(|g| g.get(&inp.item)).copied().unwrap_or(0);
                let have_s = if is_inp_instant {
                    0
                } else {
                    p_st.and_then(|s| s.get(&inp.item)).copied().unwrap_or(0)
                        + hub_st.and_then(|s| s.get(&inp.item)).copied().unwrap_or(0)
                };
                let local_ask = snap
                    .quotes
                    .get(&b_sid)
                    .and_then(|m| m.get(&inp.item))
                    .and_then(|q| q.best_ask)
                    .is_some();
                let hub_ask = !is_inp_instant
                    && snap
                        .quotes
                        .get(home_hub.as_str())
                        .and_then(|m| m.get(&inp.item))
                        .and_then(|q| q.best_ask)
                        .is_some();
                let self_ok = self_producible_items.contains(&inp.item);
                let market_ok = local_ask || hub_ask || self_ok;
                let have_tot = have_g + have_s;
                let cov = if have_tot >= inp.qty {
                    have_tot as f64 / inp.qty.max(1) as f64
                } else if market_ok {
                    reachable_missing += 1;
                    (have_tot as f64 / inp.qty.max(1) as f64).max(0.55)
                } else {
                    unreachable_missing += 1;
                    have_tot as f64 / inp.qty.max(1) as f64
                };
                min_cov = min_cov.min(cov.clamp(0.0, 2.0));
            }
            if r.power_cost > 0 {
                let pwr_have = p_ground.and_then(|g| g.get("power")).copied().unwrap_or(0);
                let pwr_ask = snap
                    .quotes
                    .get(&b_sid)
                    .and_then(|m| m.get("power"))
                    .and_then(|q| q.best_ask)
                    .is_some();
                let pwr_self = self_producible_items.contains("power");
                let pwr_cov = if pwr_have >= r.power_cost {
                    pwr_have as f64 / r.power_cost.max(1) as f64
                } else if pwr_ask || pwr_self {
                    reachable_missing += 1;
                    (pwr_have as f64 / r.power_cost.max(1) as f64).max(0.55)
                } else {
                    unreachable_missing += 1;
                    pwr_have as f64 / r.power_cost.max(1) as f64
                };
                min_cov = min_cov.min(pwr_cov.clamp(0.0, 2.0));
            }
            let missing_inputs = unreachable_missing;

            let mut out_val = 0.0;
            let mut out_stock_ratio = 0.0;
            let mut all_outputs_glutted = !r.outputs.is_empty();
            let mut total_out_units = 0.0;
            let mut unmet_survival_shortage = false;

            for out in &r.outputs {
                let market_p = est_output_value(&b_sid, &out.item);
                let shadow_p = internal_values.get(&out.item).copied().unwrap_or(market_p);
                let mut p = market_p.max(shadow_p * 0.85);
                let tot_have = company_total_stock(&out.item);
                let local_have = p_ground.and_then(|g| g.get(&out.item)).copied().unwrap_or(0)
                    + p_st.and_then(|s| s.get(&out.item)).copied().unwrap_or(0);
                let has_planet_dem = items_with_demand.contains(out.item.as_str());
                let sat_mult = if has_planet_dem || shadow_p > ref_item_price(&out.item) * 1.25 {
                    3.5
                } else {
                    1.0
                };
                let sat_thresh = (out.qty.max(1) as f64) * 32.0 * eff_hoard * sat_mult;
                let hard_glut_cap = sat_thresh * 1.45;
                let has_bid = has_active_market_bid(&b_sid, &out.item);
                let is_fuel_low =
                    Some(out.item.as_str()) == fuel_item && company_fuel < 24;
                let ground_room_ok = snap
                    .planets
                    .get(&bld.planet_id)
                    .is_none_or(|pv| pv.ground_storage_used + out.qty <= pv.ground_storage_capacity);

                let is_essential = catalog
                    .items
                    .get(&out.item)
                    .is_some_and(|it| it.has_tag("basic_survival") || it.has_tag("power"));
                let no_local_ask = snap
                    .quotes
                    .get(&b_sid)
                    .and_then(|m| m.get(&out.item))
                    .and_then(|q| q.best_ask)
                    .is_none();
                if is_essential && (no_local_ask || has_bid) && (local_have as f64) < sat_thresh * 0.5 {
                    unmet_survival_shortage = true;
                    p *= 1.45;
                }

                if !(is_fuel_low || ((has_bid || has_planet_dem) && ground_room_ok && (local_have as f64) < hard_glut_cap))
                    && ((tot_have as f64) >= hard_glut_cap || !ground_room_ok)
                {
                    // Glutted output without buyers or storage full -> turn off!
                } else {
                    all_outputs_glutted = false;
                }

                if Some(out.item.as_str()) == fuel_item {
                    if company_fuel < 16 {
                        p *= 3.5 + (16 - company_fuel) as f64 * 0.20;
                    } else if company_fuel < 28 {
                        p *= 1.0 + (28 - company_fuel) as f64 * 0.06;
                    }
                } else if !catalog.is_instant_item(&out.item)
                    && company_fuel < 8
                    && local_have >= out.qty.max(1) * 8
                {
                    p *= 0.15;
                } else if (tot_have as f64) > sat_thresh {
                    let excess_ratio = sat_thresh / (tot_have as f64);
                    p *= excess_ratio.clamp(0.05, 1.0);
                }

                let qty_eff = out.qty as f64 * bld.efficiency;
                out_val += qty_eff * p;
                total_out_units += qty_eff;
                let stock_contrib = if is_fuel_low {
                    0.0
                } else {
                    (tot_have as f64 / sat_thresh).clamp(0.0, 5.0)
                };
                out_stock_ratio += stock_contrib;
            }

            let margin = ((out_val - in_cost) / in_cost.max(1.0)).clamp(-1.0, 3.0);
            let out_stock = out_stock_ratio / r.outputs.len().max(1) as f64;
            let mut score = dot(&genome.prod_w, &[margin, min_cov, out_stock, scale_cash, 1.0]);
            if margin < -0.10 {
                // Losing recipe that would shut the plant down should never beat profitable reachable alternatives
                score -= 2.5;
            }
            if unreachable_missing > 0 {
                score -= 8.0 * (unreachable_missing as f64);
            }
            if reachable_missing > 0 {
                score -= 0.35 * (reachable_missing as f64);
            }
            if leader_recipe_hints.get(&bld.id).is_some_and(|h| h == rid) {
                score += 0.80;
            }
            if unmet_survival_shortage && missing_inputs == 0 {
                score += 1.5;
            }
            if unreachable_missing == 0 && !all_outputs_glutted {
                let out_vac = r
                    .outputs
                    .iter()
                    .map(|o| snap.supply_gap.item_vacancy.get(&o.item).copied().unwrap_or(0.0))
                    .fold(0.0f64, f64::max);
                if out_vac > 0.0 {
                    let rid_hash = rid.bytes().fold(0u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64));
                    let split = (((bld.id ^ rid_hash) % 11) as f64) * 0.04;
                    score += out_vac * 0.85 + split;
                }
                let is_civic = r.outputs.iter().any(|o| {
                    catalog
                        .items
                        .get(&o.item)
                        .is_some_and(|it| it.role == meridian_core::schema::ItemRole::PlanetSupply)
                });
                let is_heavy = r.outputs.iter().any(|o| {
                    catalog.items.get(&o.item).is_some_and(|it| {
                        matches!(
                            it.role,
                            meridian_core::schema::ItemRole::FactoryConsume
                                | meridian_core::schema::ItemRole::Capital
                        )
                    })
                });
                if is_civic {
                    score += genome.style.civic_focus * 0.65;
                }
                if is_heavy {
                    score += genome.style.heavy_focus * 0.65;
                }
            }
            if all_outputs_glutted {
                score -= 6.0;
            }
            // Sunk-cost protection: active in-progress batch + short-term switching hysteresis
            if bld.active && rid == &bld.recipe_id {
                let last_sw = mem.last_recipe_tick.get(&bld.id).copied().unwrap_or(0);
                let age = snap.tick.saturating_sub(last_sw) as f64;
                score += 0.25 * (-age / 12.0).exp();
                if bld.progress > 0 {
                    let progress_frac =
                        (bld.progress as f64 / bld.cycle_ticks.max(1) as f64).clamp(0.0, 1.0);
                    score += 0.35 + progress_frac * 0.90;
                }
            }
            // Already-owned ground inputs eliminate procurement wait/spread cost
            if !r.inputs.is_empty() && unreachable_missing == 0 {
                score += min_cov * 0.30;
            }
            if score > best_score {
                best_score = score;
                best_rid = Some(rid.as_str());
                best_margin = margin;
                best_missing_inputs = missing_inputs;
                best_all_glutted = all_outputs_glutted;
                best_unit_costs.clear();
                let unit_cost = in_cost / total_out_units.max(1.0);
                for out in &r.outputs {
                    if out.item != "waste" {
                        best_unit_costs.push((out.item.clone(), unit_cost));
                    }
                }
            }
        }

        avg_margin_sum += best_margin;
        avg_margin_cnt += 1;

        let chosen_rid = best_rid.unwrap_or(bld.recipe_id.as_str());
        let act_score = dot(&genome.active_w, &[best_margin, scale_cash, 1.0]);
        let want_active =
            !best_all_glutted && ((act_score > 0.0 && best_margin > -0.10) || best_margin > 0.05);

        // Track chronic unprofitability / glut for active industry switching
        let loss_count = {
            let loss_counter = mem.building_loss_ticks.entry(bld.id).or_insert(0);
            if best_all_glutted || best_margin < -0.05 || (best_missing_inputs > 0 && bld.idle_ticks >= 6) {
                *loss_counter = loss_counter.saturating_add(1);
            } else if want_active && best_margin > 0.02 && best_missing_inputs == 0 {
                *loss_counter = loss_counter.saturating_sub(2);
            }
            *loss_counter
        };

        if want_active {
            for (it, uc) in &best_unit_costs {
                mem.update_production_cost(it, *uc);
            }
        }

        // Auto-repair T3+ factories ONLY when durability hits 0
        if bld.tier >= 3 && bld.durability <= 0.0 {
            if let Some(ref repair_item) = catalog.repair_item {
                let need = ((bld.tier.saturating_sub(2)) as u32).max(1) * 2;
                let have_rep = snap
                    .planets
                    .get(&bld.planet_id)
                    .and_then(|p| p.ground_store.get(repair_item))
                    .copied()
                    .unwrap_or(0);
                if have_rep >= need {
                    intents.push(Intent::RepairBuilding { building_id: bld.id });
                }
            }
        }

        let min_loss_ticks = (bld.cycle_ticks.max(10) * 4).max(60);
        let zombie_ticks = (bld.cycle_ticks.max(10) * 18).max(420);

        // Consider demolishing chronically unprofitable/glutted facility to switch industries
        if demolish_candidate.is_none()
            && loss_count >= min_loss_ticks
            && !active_site_plots.contains(&bld.plot_id)
            && snap.company.buildings.len() >= 2
            && cash_f > 90.0 * cpi
        {
            let is_power_gen = catalog
                .recipes_by_building
                .get(&bld.building_type)
                .is_some_and(|rids| {
                    rids.iter().any(|rid| {
                        catalog
                            .recipes
                            .get(rid)
                            .is_some_and(|r| r.enabled && r.outputs.iter().any(|o| o.item == "power"))
                    })
                });
            let keep_critical = (is_power_gen
                && building_counts_by_type.get(bld.building_type.as_str()).copied().unwrap_or(0) <= 1)
                || (company_fuel < 12 && is_power_gen);
            if !keep_critical {
                if let Some(plot_v) = snap.company.plots.iter().find(|p| p.id == bld.plot_id) {
                    let salvage_mats = catalog
                        .buildings
                        .get(&bld.building_type)
                        .map(|bd| {
                            bd.build_cost
                                .iter()
                                .map(|q| (q.item.clone(), q.qty / 2))
                                .collect::<HashMap<_, _>>()
                        })
                        .unwrap_or_default();
                    let empty_reserved = HashMap::new();
                    let freed_slots = catalog
                        .buildings
                        .get(&bld.building_type)
                        .map(|bd| bd.slots_used)
                        .unwrap_or(1);
                    let best_alt = best_buildable_facility(
                        snap,
                        catalog,
                        plot_v,
                        freed_slots,
                        &salvage_mats,
                        &empty_reserved,
                        &est_input_cost,
                        &est_output_value,
                        &company_total_stock,
                        eff_hoard,
                        true,
                        genome.style.civic_focus,
                        genome.style.heavy_focus,
                    );
                    if let Some((_, alt_margin)) = best_alt {
                        if alt_margin >= 0.22 && alt_margin > best_margin + 0.25 {
                            demolish_candidate = Some((bld.plot_id, bld.id));
                        }
                    } else if mem.planned_build.is_none() {
                        let best_alt_plan = best_buildable_facility(
                            snap,
                            catalog,
                            plot_v,
                            freed_slots,
                            &salvage_mats,
                            &empty_reserved,
                            &est_input_cost,
                            &est_output_value,
                            &company_total_stock,
                            eff_hoard,
                            false,
                            genome.style.civic_focus,
                            genome.style.heavy_focus,
                        );
                        if let Some((plan_bt, plan_score)) = best_alt_plan {
                            if plan_score >= 0.22 && plan_score > best_margin + 0.25 {
                                demolish_candidate = Some((bld.plot_id, bld.id));
                                mem.planned_build = Some(PlannedBuild {
                                    plot_id: bld.plot_id,
                                    building_type: plan_bt,
                                    started_tick: snap.tick,
                                });
                            }
                        }
                    }
                    if demolish_candidate.is_none() && loss_count >= zombie_ticks {
                        // Chronic zombie facility (>420t stalled/unprofitable): salvage 50% mats & free slot,
                        // unless its chosen recipe outputs a good with active city demand on this planet.
                        let serves_city_demand = catalog
                            .recipes
                            .get(chosen_rid)
                            .is_some_and(|rec| {
                                rec.outputs.iter().any(|o| {
                                    snap.planets
                                        .get(&bld.planet_id)
                                        .and_then(|p| p.demands.get(&o.item))
                                        .copied()
                                        .unwrap_or(0)
                                        > 0
                                })
                            });
                        if !serves_city_demand {
                            demolish_candidate = Some((bld.plot_id, bld.id));
                        }
                    }
                }
            }
        }

        if chosen_rid != bld.recipe_id && intents.len() < MAX_INTENTS_PER_TICK {
            mem.last_recipe_tick.insert(bld.id, snap.tick);
            intents.push(Intent::SetRecipe {
                building_id: bld.id,
                recipe_id: chosen_rid.to_string(),
            });
        }
        if want_active != bld.active && intents.len() < MAX_INTENTS_PER_TICK {
            intents.push(Intent::ToggleBuilding {
                building_id: bld.id,
                active: want_active,
            });
        }

        // Step 0c (`step_buildings_and_jobs`) runs BEFORE `SetRecipe`/`ToggleBuilding`, so reserve
        // ground materials & wages consumed by the CURRENT active recipe (or standby power).
        if bld.active && (bld.progress == 0 || bld.progress + 1 >= bld.cycle_ticks.max(1)) {
            if let Some(cur_rec) = catalog.recipes.get(&bld.recipe_id) {
                est_wages_this_tick += cur_rec.labor_cost * cpi;
                if cur_rec.power_cost > 0 {
                    *est_ground_consumed
                        .entry((bld.planet_id.clone(), "power".to_string()))
                        .or_insert(0) += cur_rec.power_cost;
                }
                for inp in &cur_rec.inputs {
                    if inp.item != "waste" {
                        *est_ground_consumed
                            .entry((bld.planet_id.clone(), inp.item.clone()))
                            .or_insert(0) += inp.qty;
                    }
                }
            }
        }
        if !bld.active || bld.progress == 0 {
            if let Some(bdef) = catalog.buildings.get(&bld.building_type) {
                if bdef.standby_power > 0 {
                    *est_ground_consumed
                        .entry((bld.planet_id.clone(), "power".to_string()))
                        .or_insert(0) += bdef.standby_power;
                }
            }
        }

        if want_active {
            if let Some(rec) = catalog.recipes.get(chosen_rid) {
                let mut rec_out_val = 0.0;
                for out in &rec.outputs {
                    produced_items.insert(out.item.clone());
                    rec_out_val += out.qty as f64 * bld.efficiency * est_output_value(&b_sid, &out.item);
                }
                if rec.power_cost > 0 {
                    *needed_items.entry("power".to_string()).or_insert(0) += rec.power_cost * 3;
                    let pwr_cap = (rec_out_val / rec.power_cost.max(1) as f64) * 0.65;
                    let e = item_max_willing_pay.entry("power".to_string()).or_insert(0.0);
                    *e = e.max(pwr_cap);
                }
                for inp in &rec.inputs {
                    if inp.item != "waste" {
                        let mult = if catalog.is_instant_item(&inp.item) { 3 } else { 6 };
                        *needed_items.entry(inp.item.clone()).or_insert(0) += inp.qty * mult;
                        let in_cap = ((rec_out_val - rec.labor_cost * cpi).max(0.1)
                            / inp.qty.max(1) as f64)
                            * 0.85;
                        let e = item_max_willing_pay.entry(inp.item.clone()).or_insert(0.0);
                        *e = e.max(in_cap);
                    }
                }
            }
        }
    }

    let demolish_plot_id = demolish_candidate.map(|(pid, _)| pid);
    if let Some((plot_id, building_id)) = demolish_candidate {
        if intents.len() < MAX_INTENTS_PER_TICK {
            intents.push(Intent::DemolishFacility { plot_id, building_id });
            mem.building_loss_ticks.remove(&building_id);
        }
    }

    // Validate / clear expired or completed planned_build, and inject missing build_cost into needed_items
    if let Some(pb) = mem.planned_build.clone() {
        let plot_ok = snap
            .company
            .plots
            .iter()
            .find(|p| p.id == pb.plot_id)
            .is_some_and(|p| {
                catalog
                    .buildings
                    .get(&pb.building_type)
                    .is_some_and(|bd| p.used_slots + bd.slots_used <= p.capacity)
            });
        let (collected_qty, total_req_qty) = catalog
            .buildings
            .get(&pb.building_type)
            .map(|bdef| {
                let p_ground = snap.planets.get(home_pid).map(|p| &p.ground_store);
                let mut col = 0u32;
                let mut req_sum = 0u32;
                for req in &bdef.build_cost {
                    let have_g = p_ground.and_then(|g| g.get(&req.item)).copied().unwrap_or(0);
                    col = col.saturating_add(have_g.min(req.qty));
                    req_sum = req_sum.saturating_add(req.qty);
                }
                (col, req_sum.max(1))
            })
            .unwrap_or((0, 1));
        let progress_steps = ((collected_qty as f64 / total_req_qty as f64) * 4.0).floor() as u64;
        let deadline = pb.started_tick.saturating_add(320 + progress_steps.min(4) * 160);
        let expired = snap.tick > deadline;
        if !plot_ok || expired || !snap.company.sites.is_empty() {
            mem.planned_build = None;
        } else if let Some(bdef) = catalog.buildings.get(&pb.building_type) {
            let p_ground = snap.planets.get(home_pid).map(|p| &p.ground_store);
            // Estimate expected 240-tick net operating profit of this building to bound material WTP
            let est_daily_profit = catalog
                .recipes_by_building
                .get(&pb.building_type)
                .into_iter()
                .flatten()
                .filter_map(|rid| catalog.recipes.get(rid))
                .filter(|r| r.enabled)
                .map(|r| {
                    let out_v: f64 = r
                        .outputs
                        .iter()
                        .map(|o| o.qty as f64 * est_output_value(&home_sid, &o.item))
                        .sum();
                    let in_v: f64 = r.labor_cost * cpi
                        + r.power_cost as f64 * est_input_cost(&home_sid, "power")
                        + r.inputs
                            .iter()
                            .filter(|i| !catalog.items.get(&i.item).is_some_and(|it| it.role == meridian_core::schema::ItemRole::Byproduct))
                            .map(|i| i.qty as f64 * est_input_cost(&home_sid, &i.item))
                            .sum::<f64>();
                    let per_tick = (out_v - in_v) / (r.cycle_ticks.max(1) as f64);
                    per_tick * 240.0
                })
                .fold(0.0f64, f64::max);
            let mut missing_any = false;
            let mut total_missing_ref = 0.0f64;
            for req in &bdef.build_cost {
                let have_g = p_ground.and_then(|g| g.get(&req.item)).copied().unwrap_or(0);
                if have_g < req.qty {
                    total_missing_ref += (req.qty - have_g) as f64 * ref_item_price(&req.item);
                }
            }
            for req in &bdef.build_cost {
                let have_g = p_ground.and_then(|g| g.get(&req.item)).copied().unwrap_or(0);
                if have_g < req.qty {
                    missing_any = true;
                    let def = req.qty - have_g;
                    *needed_items.entry(req.item.clone()).or_insert(0) += def;
                    let mkt_p = est_input_cost(&home_sid, &req.item);
                    let rp = ref_item_price(&req.item);
                    let npv_mult = if total_missing_ref > 0.0 && est_daily_profit > 0.0 {
                        (1.0 + (est_daily_profit * 0.65) / total_missing_ref).clamp(1.28, 4.5)
                    } else {
                        1.5
                    };
                    let e = item_max_willing_pay.entry(req.item.clone()).or_insert(0.0);
                    *e = e.max((mkt_p * 1.15).min(rp * npv_mult).max(rp * 1.28));
                }
            }
            if !missing_any && intents.len() < MAX_INTENTS_PER_TICK {
                intents.push(Intent::BuildFacility {
                    plot_id: pb.plot_id,
                    building_type: pb.building_type,
                });
                mem.planned_build = None;
            }
        }
    }

    // Reserve minimal building_mat only if no planned_build is active
    let has_free_plot_slots = snap
        .company
        .plots
        .iter()
        .any(|p| p.used_slots < p.capacity);
    if mem.planned_build.is_none()
        && has_free_plot_slots
        && snap.company.sites.is_empty()
        && cash_f > safety_cash_floor * 1.1
        && catalog.items.contains_key("building_mat")
    {
        let home_g_bmat = snap
            .planets
            .get(home_pid)
            .and_then(|p| p.ground_store.get("building_mat"))
            .copied()
            .unwrap_or(0);
        if home_g_bmat < 60 {
            let e = needed_items.entry("building_mat".to_string()).or_insert(0);
            *e = (*e).max(60 - home_g_bmat);
        }
    }

    // Track ships needing urgent fuel at their current station so they don't strand away from home
    let mut urgent_fuel_at_station: HashMap<String, u32> = HashMap::new();
    if let Some(fit) = fuel_item {
        *needed_items.entry(fit.to_string()).or_insert(0) += 20;
        for ship in &snap.company.ships {
            if ship.fuel < ship.fuel_capacity / 2 && ship.location.starts_with("ST:") {
                let st_fuel = snap
                    .company
                    .station_stores
                    .get(&ship.location)
                    .and_then(|m| m.get(fit))
                    .copied()
                    .unwrap_or(0);
                let need = ship.fuel_capacity.saturating_sub(ship.fuel);
                if st_fuel < need {
                    let e = urgent_fuel_at_station.entry(ship.location.clone()).or_insert(0);
                    *e = (*e).max(need - st_fuel);
                }
            }
        }
    }

    // Track ships needing urgent repair parts at their current station
    let mut urgent_repair_at_station: HashMap<String, u32> = HashMap::new();
    if let Some(rit) = repair_item {
        let mut total_rep_need = 0u32;
        for ship in &snap.company.ships {
            if ship.durability < 80.0 {
                let need = ship.size.repair_cost();
                total_rep_need += need;
                if ship.location.starts_with("ST:") {
                    let st_rep = snap
                        .company
                        .station_stores
                        .get(&ship.location)
                        .and_then(|m| m.get(rit))
                        .copied()
                        .unwrap_or(0);
                    if st_rep < need {
                        let e = urgent_repair_at_station
                            .entry(ship.location.clone())
                            .or_insert(0);
                        *e = (*e).max(need - st_rep);
                    }
                }
            }
        }
        if total_rep_need > 0 {
            *needed_items.entry(rit.to_string()).or_insert(0) += total_rep_need.max(4);
        }
    }

    // 2. Market Head: real cost + subjective price belief, zero order thrashing & zero Hub spam
    let mut own_orders_by_key: HashMap<(String, String), Vec<_>> = HashMap::new();
    for o in &snap.company.open_orders {
        own_orders_by_key
            .entry((o.station_id.clone(), o.item_id.clone()))
            .or_default()
            .push(o);
    }

    let mut active_orders_left =
        MAX_ACTIVE_ORDERS_PER_COMPANY.saturating_sub(snap.company.open_orders.len());
    let market_intent_cap = MAX_INTENTS_PER_TICK.saturating_sub(6);
    let mut cancelled_order_ids: HashSet<u64> = HashSet::new();

    let mut docked_fuel_reserve: HashMap<String, u32> = HashMap::new();
    let mut docked_export_cap: HashMap<String, u32> = HashMap::new();
    for ship in &snap.company.ships {
        if !ship.is_busy && ship.location.starts_with("ST:") {
            *docked_fuel_reserve.entry(ship.location.clone()).or_insert(0) += 6;
            *docked_export_cap.entry(ship.location.clone()).or_insert(0) += ship.capacity;
        }
    }

    // Cancel strictly duplicate or unneeded Buy orders; do NOT blindly expire orders every 24/36T
    for ((sid, item_id), olist) in &own_orders_by_key {
        if intents.len() >= market_intent_cap {
            break;
        }
        if olist.len() > 1 {
            // Consolidate legacy duplicate orders down to 1
            for o in olist.iter().skip(1) {
                if intents.len() >= market_intent_cap {
                    break;
                }
                intents.push(Intent::CancelOrder { order_id: o.order_id });
                cancelled_order_ids.insert(o.order_id);
                active_orders_left += 1;
            }
        }
        let o = olist[0];
        let age = snap.tick.saturating_sub(o.created_tick);
        let is_urgent_rep = (Some(item_id.as_str()) == repair_item
            && urgent_repair_at_station.contains_key(sid))
            || (Some(item_id.as_str()) == fuel_item
                && urgent_fuel_at_station.contains_key(sid));
        let is_ship_order = matches!(
            item_id.as_str(),
            "ship_small" | "ship_medium" | "ship_large"
        );
        let is_unneeded_buy = o.side == OrderSide::Buy
            && !needed_items.contains_key(item_id)
            && !is_urgent_rep
            && !(is_ship_order && snap.company.ships.len() < 4)
            && age >= 18;
        let q_opt = snap.quotes.get(sid).and_then(|m| m.get(item_id));
        let band_base_m = q_opt
            .map(|q| {
                if q.last_price > 0 {
                    q.last_price
                } else {
                    to_money(ref_item_price(item_id))
                }
            })
            .unwrap_or_else(|| to_money(ref_item_price(item_id)));
        let band_cap_f = from_money(price_band_max(band_base_m));
        let is_out_of_band = from_money(o.price) > band_cap_f * 0.95;
        if (is_unneeded_buy || is_out_of_band) && !cancelled_order_ids.contains(&o.order_id) {
            intents.push(Intent::CancelOrder { order_id: o.order_id });
            cancelled_order_ids.insert(o.order_id);
            active_orders_left += 1;
        }
    }

    // Watch home station, any station where we hold inventory, all reachable system planet stations
    // (for cross-planet selling), any station with a stranded damaged ship, plus Hub if relevant.
    let mut watched_set: HashSet<String> = HashSet::new();
    watched_set.insert(home_sid.clone());
    watched_set.insert(home_hub.clone());
    for sid in snap.company.station_stores.keys() {
        watched_set.insert(sid.clone());
    }
    for sid in &system_planet_stations {
        watched_set.insert(sid.clone());
    }
    for sid in urgent_repair_at_station.keys() {
        watched_set.insert(sid.clone());
    }
    for sid in urgent_fuel_at_station.keys() {
        watched_set.insert(sid.clone());
    }
    let mut watched_stations: Vec<String> = watched_set.into_iter().collect();
    watched_stations.sort();

    let mut item_ids: Vec<&String> = catalog.items.keys().collect();
    item_ids.sort();

    let total_owned_item = |item_id: &str| -> u32 {
        let g = snap
            .planets
            .get(home_pid)
            .and_then(|p| p.ground_store.get(item_id))
            .copied()
            .unwrap_or(0);
        if catalog.is_instant_item(item_id) {
            return g;
        }
        let st_sum: u32 = snap
            .company
            .station_stores
            .values()
            .filter_map(|m| m.get(item_id))
            .sum();
        g + st_sum
    };

    let mut desired_orders: Vec<(String, String, OrderSide, u32, f64, f64)> = Vec::new();
    let mut key_buf = String::with_capacity(32);

    for sid in &watched_stations {
        let Some(station_quotes) = snap.quotes.get(sid) else {
            continue;
        };
        let st_inv = snap.company.station_stores.get(sid);
        let g_inv = sid
            .strip_prefix("ST:")
            .and_then(|pid| snap.planets.get(pid))
            .map(|p| &p.ground_store);

        for item_id in &item_ids {
            let Some(q) = station_quotes.get(*item_id) else {
                continue;
            };
            let is_instant = catalog.is_instant_item(*item_id);
            if is_instant && sid != &home_sid {
                continue;
            }
            let last_p = from_money(q.last_price).max(0.01);
            let ref_p = ref_item_price(item_id);
            let fast_dev = ((last_p - from_money(q.ema_fast)) / last_p).clamp(-0.5, 0.5);
            let slow_dev = ((last_p - from_money(q.ema_slow)) / last_p).clamp(-0.5, 0.5);
            let spread = match (q.best_bid, q.best_ask) {
                (Some(b), Some(a)) if a > b => (from_money(a - b) / last_p).clamp(0.0, 1.0),
                _ => 0.25,
            };

            let raw_st_qty = st_inv.and_then(|m| m.get(*item_id)).copied().unwrap_or(0);
            let raw_g_qty = {
                let g_raw = g_inv.and_then(|m| m.get(*item_id)).copied().unwrap_or(0);
                let pid_str = sid.strip_prefix("ST:").unwrap_or(home_pid.as_str());
                let used = est_ground_consumed
                    .get(&(pid_str.to_string(), (*item_id).clone()))
                    .copied()
                    .unwrap_or(0);
                g_raw.saturating_sub(used)
            };
            let total_avail = raw_st_qty + raw_g_qty;
            let self_keep = if sid == &home_sid {
                let k = needed_items.get(*item_id).copied().unwrap_or(0);
                if Some((*item_id).as_str()) == fuel_item {
                    let home_g_fuel = g_inv.and_then(|m| m.get(*item_id)).copied().unwrap_or(0);
                    let dock_res = docked_fuel_reserve.get(sid).copied().unwrap_or(0);
                    if home_g_fuel >= 25 {
                        dock_res.max(8)
                    } else {
                        k.max(12).max(dock_res)
                    }
                } else {
                    k
                }
            } else if Some((*item_id).as_str()) == fuel_item {
                docked_fuel_reserve.get(sid).copied().unwrap_or(0).max(6)
            } else {
                0
            };
            let ship_cap_here = docked_export_cap.get(sid).copied().unwrap_or(0);
            let export_reserve = if ship_cap_here > 0
                && !is_instant
                && raw_st_qty > self_keep
                && Some((*item_id).as_str()) != fuel_item
            {
                let local_bid_f = q.best_bid.map(from_money).unwrap_or(0.0);
                let fuel_unit_c = est_input_cost(sid, fuel_item.unwrap_or("fuel"));
                let has_better_export = system_planet_stations.iter().any(|other_sid| {
                    if other_sid == sid {
                        return false;
                    }
                    let Some((_, req_f)) = snap.route_cost(sid, other_sid) else {
                        return false;
                    };
                    let avail_q = (raw_st_qty - self_keep).min(ship_cap_here) as f64;
                    let trip_f = req_f as f64 * fuel_unit_c * 2.0;
                    snap.quotes
                        .get(other_sid)
                        .and_then(|m| m.get(*item_id))
                        .and_then(|oq| oq.best_bid)
                        .is_some_and(|ob| {
                            let ob_f = from_money(ob);
                            ob_f > local_bid_f.max(ref_p * 0.7) * 1.12
                                && ob_f * avail_q > trip_f * 2.2 + local_bid_f * avail_q
                        })
                });
                let is_cons = catalog
                    .items
                    .get(*item_id)
                    .is_some_and(|i| i.role == ItemRole::PlanetSupply);
                let hub_seed_reserve = sid == &home_sid
                    && !is_cons
                    && genome.style.trade_focus >= 0.40
                    && (raw_st_qty - self_keep) >= 8
                    && snap
                        .quotes
                        .get(&home_hub)
                        .and_then(|m| m.get(*item_id))
                        .and_then(|hq| hq.best_ask)
                        .is_none()
                    && snap
                        .company
                        .station_stores
                        .get(&home_hub)
                        .and_then(|m| m.get(*item_id))
                        .copied()
                        .unwrap_or(0)
                        < 12;
                if has_better_export {
                    (raw_st_qty - self_keep).min(ship_cap_here)
                } else if hub_seed_reserve {
                    (raw_st_qty - self_keep).min(ship_cap_here).min(12)
                } else {
                    0
                }
            } else {
                0
            };

            let sellable_qty = total_avail
                .saturating_sub(if Some((*item_id).as_str()) == fuel_item {
                    self_keep.max(6)
                } else {
                    self_keep / 2
                })
                .saturating_sub(export_reserve);
            let inv_ratio = (sellable_qty as f64 / 20.0).clamp(0.0, 2.0);
            let feats = [spread, fast_dev, slow_dev, inv_ratio, scale_cash, 1.0];
            let b_score = dot(&genome.buy_w, &feats);
            let s_score = dot(&genome.sell_w, &[spread, fast_dev, slow_dev, inv_ratio, scale_cash, 1.0]);

            // Desperation factor for discounting stalled/glutted stock or relieving cash crunch
            let tot_stock = company_total_stock(item_id);
            let stock_glut = ((tot_stock as f64 / (60.0 * eff_hoard)) - 0.8).clamp(0.0, 1.0);
            let desperation = cash_desperation.max(stock_glut * 0.75);

            // Update missed-order belief once an old open order has sat past `MISSED_REVIEW_AGE`
            key_buf.clear();
            key_buf.push_str(sid);
            key_buf.push('|');
            key_buf.push_str(item_id);
            let open_list = own_orders_by_key.get(&(sid.clone(), (*item_id).clone()));
            if let Some(olist) = open_list {
                if let Some(o) = olist.first() {
                    let age = snap.tick.saturating_sub(o.created_tick);
                    let last_cd = mem.order_cooldown_tick.get(key_buf.as_str()).copied().unwrap_or(0);
                    if age >= MISSED_REVIEW_AGE && snap.tick.saturating_sub(last_cd) >= MISSED_REVIEW_AGE {
                        mem.on_order_missed(
                            snap.tick,
                            sid,
                            item_id,
                            o.side == OrderSide::Buy,
                            last_p.min(ref_p * 4.0),
                            desperation,
                        );
                    }
                }
            }

            let belief = if let Some(b) = mem.beliefs.get(key_buf.as_str()) {
                b.clone()
            } else {
                let b = PriceBelief::new(last_p.min(ref_p * 4.0), snap.tick);
                mem.beliefs.insert(key_buf.clone(), b.clone());
                b
            };

            let need_target = needed_items.get(*item_id).copied().unwrap_or(0);
            let urgent_rep_here = if Some((*item_id).as_str()) == repair_item {
                urgent_repair_at_station.get(sid).copied().unwrap_or(0)
            } else if Some((*item_id).as_str()) == fuel_item {
                urgent_fuel_at_station.get(sid).copied().unwrap_or(0)
            } else {
                0
            };

            let owned_for_buy = if Some((*item_id).as_str()) == fuel_item {
                let g_fuel = snap
                    .planets
                    .get(home_pid)
                    .and_then(|p| p.ground_store.get(*item_id))
                    .copied()
                    .unwrap_or(0);
                let ship_stranded_at_home_st = sid == &home_sid
                    && snap
                        .company
                        .ships
                        .iter()
                        .any(|s| !s.is_busy && s.location == home_sid)
                    && raw_st_qty < 4;
                if ship_stranded_at_home_st {
                    raw_st_qty
                } else if g_fuel < 12 && sid == &home_sid {
                    g_fuel
                } else {
                    total_owned_item(item_id)
                }
            } else {
                total_owned_item(item_id)
            };
            let eff_need = if Some((*item_id).as_str()) == fuel_item
                && sid == &home_sid
                && snap
                    .company
                    .ships
                    .iter()
                    .any(|s| !s.is_busy && s.location == home_sid)
                && raw_st_qty < 4
            {
                need_target.max(6)
            } else {
                need_target
            };
            let deficit = eff_need.saturating_sub(owned_for_buy).max(urgent_rep_here);

            let want_local_buy = (sid == &home_sid && deficit > 0) || urgent_rep_here > 0;
            let want_hub_buy = sid == &home_hub
                && deficit > 0
                && !is_instant
                && snap
                    .quotes
                    .get(&home_sid)
                    .and_then(|m| m.get(*item_id))
                    .and_then(|lq| lq.best_ask)
                    .is_none()
                && (q.best_ask.is_some() || q.best_bid.is_none());

            // Merchants with strong trade_focus may opportunistically buy underpriced physical goods to export
            // (never buy ships via arbitrage since bought ships turn into Fleet vessels rather than cargo).
            let is_ship_item = matches!(
                (*item_id).as_str(),
                "ship_small" | "ship_medium" | "ship_large"
            );
            let want_arb_buy = !want_local_buy
                && !want_hub_buy
                && !is_instant
                && !is_ship_item
                && (genome.style.trade_focus > 0.20 || genome.style.trader_affinity > 0.25)
                && sellable_qty == 0
                && raw_st_qty < (24.0 * eff_hoard) as u32
                && cash_f > safety_cash_floor * 1.25
                && q.best_ask.is_some_and(|ba| {
                    let ba_f = from_money(ba);
                    (ba_f <= ref_p * 0.85 && ba_f <= belief.mid() * 0.90)
                        || (ba_f <= ref_p * 1.6 && est_output_value(sid, item_id) >= ba_f * 1.25)
                });

            let band_base_m = if q.last_price > 0 {
                q.last_price
            } else {
                to_money(ref_p)
            };
            let band_cap_f = from_money(price_band_max(band_base_m));

            let (want_side, qty, target_price_f) = if sellable_qty > 0
                && (s_score > 0.10 || produced_items.contains(*item_id) || raw_st_qty >= 4)
            {
                // Real cost floor + subjective belief + personal markup - desperation liquidation discount
                let cost_anchor = mem
                    .cost_basis
                    .get(*item_id)
                    .copied()
                    .unwrap_or_else(|| ref_p * 0.85);
                let market_anchor = belief
                    .mid()
                    .min(ref_p * 8.0)
                    .min(last_p.max(ref_p) * 2.5);
                let ask_mult = (1.0 + belief.ask_margin + eff_markup - desperation * 0.42).clamp(0.45, 2.2);
                let desired_ask = (cost_anchor.max(market_anchor * 0.6) * ask_mult)
                    .min(band_cap_f * 0.90)
                    .max(0.02 * cpi);

                let ask_p = if let Some(bb) = q.best_bid {
                    let bb_f = from_money(bb);
                    let floor_accept = cost_anchor * (1.0 - desperation * 0.35);
                    if bb_f >= desired_ask * 0.94 || (desperation > 0.25 && bb_f >= floor_accept * 0.85)
                    {
                        bb_f
                    } else {
                        desired_ask
                    }
                } else {
                    desired_ask
                };
                let frac = ((s_score.max(0.40) + desperation * 0.5) / 1.8).clamp(0.35, 1.0);
                let q_sell = ((sellable_qty as f64 * frac).round() as u32)
                    .clamp(1, sellable_qty.min(MAX_ORDER_QTY));
                (Some(OrderSide::Sell), q_sell, ask_p.clamp(0.02, band_cap_f * 0.95))
            } else if (want_local_buy || want_hub_buy || want_arb_buy)
                && (b_score > -0.65 || urgent_rep_here > 0)
                && cash_f > ref_p.min(last_p) * 1.2
            {
                // Cap willing buy price by downstream economics (WTP); during stockout, do not pin to stale last_p
                let is_ship_essential = Some((*item_id).as_str()) == fuel_item
                    || Some((*item_id).as_str()) == repair_item;
                let econ_cap = item_max_willing_pay
                    .get(*item_id)
                    .copied()
                    .unwrap_or_else(|| {
                        if is_ship_essential {
                            ref_p * 8.0
                        } else {
                            ref_p * 2.5
                        }
                    });
                let is_stockout_need =
                    q.best_ask.is_none() && (need_target > 0 || urgent_rep_here > 0);
                let hard_bid_cap = if is_stockout_need {
                    econ_cap
                        .max(ref_p * 2.0)
                        .min(ref_p * 8.0)
                        .min(band_cap_f * 0.90)
                } else {
                    econ_cap
                        .max(ref_p * 1.4)
                        .min(ref_p * 8.0)
                        .min(last_p.max(ref_p) * 2.4)
                        .min(band_cap_f * 0.80)
                };

                let bid_p = if let Some(ba) = q.best_ask {
                    let ba_f = from_money(ba);
                    if ba_f <= hard_bid_cap {
                        (ba_f * 1.01).min(hard_bid_cap).max(0.02)
                    } else {
                        hard_bid_cap.max(0.02)
                    }
                } else {
                    let base = if is_stockout_need {
                        last_p.max(belief.mid()).max(ref_p * 0.65)
                    } else {
                        last_p.min(ref_p * 2.0).max(belief.mid() * 0.85)
                    };
                    (base * (1.0 + belief.bid_margin).clamp(0.65, 4.5))
                        .min(hard_bid_cap)
                        .max(0.02)
                };

                let spend_frac = if urgent_rep_here > 0 { 0.40 } else { 0.22 };
                let budget = cash_f * spend_frac;
                let max_aff = (budget / bid_p).floor().clamp(0.0, u32::MAX as f64) as u32;
                let want_q = if urgent_rep_here > 0 {
                    urgent_rep_here.max(deficit)
                } else if want_arb_buy {
                    (12.0 * genome.style.trader_affinity.max(0.5) * eff_hoard)
                        .round()
                        .clamp(6.0, 24.0) as u32
                } else {
                    deficit
                };
                let q_buy = want_q.min(120).min(max_aff);
                if q_buy > 0 {
                    (Some(OrderSide::Buy), q_buy, bid_p)
                } else {
                    (None, 0, 0.0)
                }
            } else {
                (None, 0, 0.0)
            };

            if let Some(side) = want_side {
                desired_orders.push((sid.clone(), (*item_id).clone(), side, qty, target_price_f, band_cap_f));
            }
        }
    }

    // Prioritize Sell orders and urgent ship-repair Buy orders first
    desired_orders.sort_by_key(|d| match d.2 {
        OrderSide::Sell => 0u8,
        OrderSide::Buy => {
            if Some(d.1.as_str()) == repair_item && urgent_repair_at_station.contains_key(&d.0) {
                0u8
            } else {
                1u8
            }
        }
    });

    let mut st_sold_this_tick: HashMap<(String, String), u32> = HashMap::new();
    let mut g_sold_instant_this_tick: HashMap<(String, String), u32> = HashMap::new();
    let mut cash_rem_f = (cash_f - est_wages_this_tick).max(0.0) * 0.98;

    for (sid, item_id, side, qty, target_price_f, band_cap_f) in desired_orders {
        if intents.len() >= market_intent_cap {
            break;
        }
        let target_price = to_money(target_price_f);
        key_buf.clear();
        key_buf.push_str(&sid);
        key_buf.push('|');
        key_buf.push_str(&item_id);
        let existing = own_orders_by_key.get(&(sid.clone(), item_id.clone()));
        let mut skip_create = false;
        let last_cd = mem.order_cooldown_tick.get(key_buf.as_str()).copied().unwrap_or(0);
        let cooldown_ok = snap.tick.saturating_sub(last_cd) >= ORDER_COOLDOWN_TICKS;

        if let Some(olist) = existing {
            if let Some(o) = olist.first() {
                if cancelled_order_ids.contains(&o.order_id) {
                    // Already cancelled earlier this tick (e.g. side_flip from unneeded buy)
                } else {
                    let cur_p = from_money(o.price).max(0.01);
                    let price_diff = (cur_p - target_price_f).abs() / cur_p.max(target_price_f).max(0.01);
                    let age = snap.tick.saturating_sub(o.created_tick);
                    let side_flip = o.side != side;
                    let out_of_band = cur_p > band_cap_f * 0.96;
                    let should_reprice = price_diff > 0.18 && age >= ORDER_COOLDOWN_TICKS && cooldown_ok;
                    if side_flip || out_of_band || should_reprice {
                        if intents.len() < market_intent_cap {
                            intents.push(Intent::CancelOrder { order_id: o.order_id });
                            cancelled_order_ids.insert(o.order_id);
                            active_orders_left += 1;
                            mem.order_cooldown_tick.insert(key_buf.clone(), snap.tick);
                        } else {
                            skip_create = true;
                        }
                    } else {
                        skip_create = true;
                    }
                }
            }
        }
        if !skip_create && intents.len() < market_intent_cap && active_orders_left > 0 {
            let mut exec_qty = qty;
            if side == OrderSide::Buy {
                let max_aff_rem =
                    (cash_rem_f / target_price_f.max(0.01)).floor().clamp(0.0, u32::MAX as f64) as u32;
                exec_qty = exec_qty.min(max_aff_rem);
                if exec_qty == 0 {
                    continue;
                }
                cash_rem_f = (cash_rem_f - exec_qty as f64 * target_price_f).max(0.0);
            } else {
                let st_have = snap
                    .company
                    .station_stores
                    .get(&sid)
                    .and_then(|m| m.get(&item_id))
                    .copied()
                    .unwrap_or(0);
                if !catalog.is_instant_item(&item_id) {
                    exec_qty = exec_qty.min(st_have);
                    if exec_qty == 0 {
                        continue;
                    }
                }
                let used_st = exec_qty.min(st_have);
                if used_st > 0 {
                    *st_sold_this_tick
                        .entry((sid.clone(), item_id.clone()))
                        .or_insert(0) += used_st;
                }
                if used_st < exec_qty && catalog.is_instant_item(&item_id) {
                    if let Some(pid) = sid.strip_prefix("ST:") {
                        *g_sold_instant_this_tick
                            .entry((pid.to_string(), item_id.clone()))
                            .or_insert(0) += exec_qty - used_st;
                    }
                }
            }
            intents.push(Intent::CreateOrder {
                station_id: sid,
                side,
                item_id,
                qty: exec_qty,
                price: target_price,
            });
            mem.order_cooldown_tick.insert(key_buf.clone(), snap.tick);
            active_orders_left -= 1;
        }
    }

    // Deploy idle ship hulls sitting in home ground_store or station_stores when company has < 5 vessels
    if snap.company.ships.len() < 5 && intents.len() < MAX_INTENTS_PER_TICK {
        let mut deployed = false;
        if let Some(hg) = snap.planets.get(home_pid).map(|p| &p.ground_store) {
            for ship_item in ["ship_large", "ship_medium", "ship_small"] {
                if hg.get(ship_item).copied().unwrap_or(0) > 0 {
                    intents.push(Intent::DeployShip {
                        location: home_pid.clone(),
                        ship_type: ship_item.to_string(),
                        qty: 1,
                    });
                    deployed = true;
                    break;
                }
            }
        }
        if !deployed {
            if let Some(st) = snap.company.station_stores.get(&home_sid) {
                for ship_item in ["ship_large", "ship_medium", "ship_small"] {
                    if st.get(ship_item).copied().unwrap_or(0) > 0 {
                        intents.push(Intent::DeployShip {
                            location: home_sid.clone(),
                            ship_type: ship_item.to_string(),
                            qty: 1,
                        });
                        break;
                    }
                }
            }
        }
    }

    // 3. Independent Fleet & Logistics Subsystem (coupled via internal_values, needed_items & shared ledger)
    let mut loc_used_this_tick: HashMap<(String, String), u32> = HashMap::new();
    for ((sid, it), &q) in &st_sold_this_tick {
        *loc_used_this_tick.entry((sid.clone(), it.clone())).or_insert(0) += q;
    }
    for ((pid, it), &q) in &est_ground_consumed {
        *loc_used_this_tick.entry((pid.clone(), it.clone())).or_insert(0) += q;
    }
    for ((pid, it), &q) in &g_sold_instant_this_tick {
        *loc_used_this_tick.entry((pid.clone(), it.clone())).or_insert(0) += q;
    }

    let fleet_ctx = crate::npc_fleet::FleetContext {
        snap,
        catalog,
        genome,
        home_pid,
        home_sid: &home_sid,
        home_hub: &home_hub,
        home_sys: &home_sys,
        fuel_item,
        repair_item,
        needed_items: &needed_items,
        internal_values: &internal_values,
        shipping_pressure,
    };
    crate::npc_fleet::run_fleet_tasks(
        &fleet_ctx,
        &mut mem.ship_tasks,
        &mut loc_used_this_tick,
        &mut intents,
    );

    // 4. Expansion & Bank Head (economic friction / ROI-gated instead of fixed hard building/plot caps)
    if intents.len() < MAX_INTENTS_PER_TICK {
        let free_slots: u32 = snap
            .company
            .plots
            .iter()
            .map(|p| p.capacity.saturating_sub(p.used_slots))
            .sum();
        let total_cap: u32 = snap.company.plots.iter().map(|p| p.capacity).sum();
        let free_ratio = if total_cap > 0 {
            free_slots as f64 / total_cap as f64
        } else {
            0.0
        };
        let avg_margin = if avg_margin_cnt > 0 {
            avg_margin_sum / avg_margin_cnt as f64
        } else {
            0.0
        };
        let exp_score = dot(&genome.expand_w, &[scale_cash, free_ratio, avg_margin, 1.0])
            + eff_risk * 0.25
            - genome.style.trade_focus.max(0.0) * 0.20
            + mem.strategic.capacity_pressure() * 0.20
            - shipping_pressure * 0.20;
        let bld_cnt = snap.company.buildings.len();
        let min_exp_cash = safety_cash_floor + (bld_cnt as f64 + 1.0) * 220.0 * cpi;
        let has_building_site_in_progress = !snap.company.sites.is_empty();

        // Coupled Fleet Expansion: when ~100t shipping_pressure is high and cash allows, buy another vessel
        let mut bought_ship = false;
        if shipping_pressure > 0.48
            && snap.company.ships.len() < 4
            && cash_f > safety_cash_floor * 1.4
            && active_orders_left > 0
        {
            'ship_search: for st_id in [&home_sid, &home_hub] {
                for ship_item in ["ship_medium", "ship_small"] {
                    let already_owned = total_owned_item(ship_item) > 0;
                    if already_owned {
                        continue;
                    }
                    if let Some(q) = snap.quotes.get(st_id.as_str()).and_then(|m| m.get(ship_item)) {
                        if let Some(ba) = q.best_ask {
                            let ba_f = from_money(ba);
                            let ref_s = ref_item_price(ship_item);
                            if ba_f <= ref_s * 1.8 && cash_f > ba_f + safety_cash_floor {
                                intents.push(Intent::CreateOrder {
                                    station_id: st_id.clone(),
                                    side: OrderSide::Buy,
                                    item_id: ship_item.to_string(),
                                    qty: 1,
                                    price: ba,
                                });
                                bought_ship = true;
                                break 'ship_search;
                            }
                        }
                    }
                }
            }
            // If no seller ask exists yet, post a standing limit bid at home_sid so assembly_t3 factories see demand
            if !bought_ship
                && total_owned_item("ship_small") == 0
                && total_owned_item("ship_medium") == 0
                && intents.len() < MAX_INTENTS_PER_TICK
                && !own_orders_by_key.contains_key(&(home_sid.clone(), "ship_small".to_string()))
            {
                if let Some(q) = snap.quotes.get(home_sid.as_str()).and_then(|m| m.get("ship_small")) {
                    let ref_s = ref_item_price("ship_small");
                    let band_base_m = if q.last_price > 0 {
                        q.last_price
                    } else {
                        to_money(ref_s)
                    };
                    let band_cap_f = from_money(price_band_max(band_base_m));
                    let bid_f = (ref_s * 1.25).min(band_cap_f * 0.90);
                    if bid_f > 1.0 && cash_f > bid_f + safety_cash_floor {
                        intents.push(Intent::CreateOrder {
                            station_id: home_sid.clone(),
                            side: OrderSide::Buy,
                            item_id: "ship_small".to_string(),
                            qty: 1,
                            price: to_money(bid_f),
                        });
                        bought_ship = true;
                    }
                }
            }
        }

        let comp_hash_tick = snap
            .company
            .id
            .bytes()
            .fold(0u64, |acc, b| acc.wrapping_mul(131).wrapping_add(b as u64));
        let run_expand_scan = (snap.tick.wrapping_add(comp_hash_tick)) % 4 == 0;

        if !bought_ship
            && !has_building_site_in_progress
            && cash_f > safety_cash_floor * 1.1
        {
            if let Some(target_plot) = snap
                .company
                .plots
                .iter()
                .find(|p| p.used_slots < p.capacity && Some(p.id) != demolish_plot_id)
            {
                if run_expand_scan {
                    let empty_map = HashMap::new();
                    let mut reserved_mats: HashMap<String, u32> = HashMap::new();
                    for ((loc, it), &q) in &loc_used_this_tick {
                        if loc == &target_plot.planet_id {
                            *reserved_mats.entry(it.clone()).or_insert(0) += q;
                        }
                    }
                    let best_immediate = best_buildable_facility(
                        snap,
                        catalog,
                        target_plot,
                        0,
                        &empty_map,
                        &reserved_mats,
                        &est_input_cost,
                        &est_output_value,
                        &company_total_stock,
                        eff_hoard,
                        true,
                        genome.style.civic_focus,
                        genome.style.heavy_focus,
                    )
                    .filter(|(_, m)| *m > 0.08);

                    let best_planned = if mem.planned_build.is_none() {
                        best_buildable_facility(
                            snap,
                            catalog,
                            target_plot,
                            0,
                            &empty_map,
                            &reserved_mats,
                            &est_input_cost,
                            &est_output_value,
                            &company_total_stock,
                            eff_hoard,
                            false,
                            genome.style.civic_focus,
                            genome.style.heavy_focus,
                        )
                        .filter(|(_, m)| *m > 0.15)
                    } else {
                        None
                    };

                    match (best_immediate, best_planned) {
                        (Some((imm_bt, imm_s)), Some((plan_bt, plan_s)))
                            if plan_bt != imm_bt && plan_s > imm_s + 0.5 =>
                        {
                            mem.planned_build = Some(PlannedBuild {
                                plot_id: target_plot.id,
                                building_type: plan_bt,
                                started_tick: snap.tick,
                            });
                        }
                        (Some((imm_bt, _)), _) => {
                            intents.push(Intent::BuildFacility {
                                plot_id: target_plot.id,
                                building_type: imm_bt,
                            });
                        }
                        (None, Some((plan_bt, _))) => {
                            mem.planned_build = Some(PlannedBuild {
                                plot_id: target_plot.id,
                                building_type: plan_bt,
                                started_tick: snap.tick,
                            });
                        }
                        (None, None) => {}
                    }
                }
            } else if snap.company.plots.len() < 5
                && cash_f > min_exp_cash
                && (exp_score > 0.55 && avg_margin > 0.05 || cash_f > safety_cash_floor * 2.5)
            {
                if let Some(p_view) = snap.planets.get(home_pid) {
                    let prim_price = p_view.primary_land_price;
                    let best_listing = p_view
                        .land_listings
                        .iter()
                        .filter(|l| prim_price.is_some() || l.seller_id == "BANK")
                        .min_by_key(|l| l.ask_price);
                    // Rank unclaimed slots purely by average terrain quality + capacity (no profession lock!)
                    let best_unclaimed_slot = snap
                        .public_tiles
                        .get(home_pid)
                        .and_then(|tiles| {
                            tiles
                                .iter()
                                .filter(|t| t.status == "unclaimed")
                                .max_by(|a, b| {
                                    let score = |t: &meridian_core::PublicLandTileView| -> f64 {
                                        let avg_mod = if t.building_mods.is_empty() {
                                            1.0
                                        } else {
                                            t.building_mods.values().sum::<f64>()
                                                / t.building_mods.len() as f64
                                        };
                                        avg_mod + (t.capacity as f64) * 0.08
                                    };
                                    score(a)
                                        .partial_cmp(&score(b))
                                        .unwrap_or(std::cmp::Ordering::Equal)
                                })
                                .map(|t| t.slot_id)
                        });
                    let (target_slot, target_lid, land_p) =
                        match (best_listing, prim_price, best_unclaimed_slot) {
                            (Some(lst), Some(pp), _) if lst.ask_price <= pp => {
                                (None, Some(lst.listing_id), Some(lst.ask_price))
                            }
                            (Some(lst), None, _) => (None, Some(lst.listing_id), Some(lst.ask_price)),
                            (_, Some(pp), Some(sid)) => (Some(sid), None, Some(pp)),
                            (Some(lst), _, None) => (None, Some(lst.listing_id), Some(lst.ask_price)),
                            _ => (None, None, None),
                        };
                    // Account for ongoing multi-plot land tax burden before buying extra land
                    let extra_plot_hurdle = (snap.company.plots.len() as f64) * 450.0 * cpi;
                    if let Some(cost) = land_p {
                        if snap.company.cash > cost + to_money(safety_cash_floor + extra_plot_hurdle) {
                            intents.push(Intent::BuyPlot {
                                planet_id: home_pid.clone(),
                                slot_id: target_slot,
                                listing_id: target_lid,
                            });
                        }
                    }
                }
            }
        }
    }

    if intents.len() < MAX_INTENTS_PER_TICK {
        let rate_bps = snap
            .planets
            .get(home_pid)
            .map(|p| p.bank_rate_bps)
            .unwrap_or(500);
        let rate_norm = (rate_bps as f64 / 50.0).clamp(0.0, 2.0);
        let bank_s = dot(&genome.bank_w, &[scale_cash, debt_ratio, rate_norm, 1.0]);
        let debt_overdue = snap
            .company
            .debt_due_tick
            .is_some_and(|due| snap.tick >= due);
        if debt_f > 10.0 && cash_f > safety_cash_floor * 1.15 && (bank_s > 0.45 || rate_bps > 900) {
            let pay = ((cash_f - safety_cash_floor) * 0.45).min(debt_f);
            if pay > 5.0 * cpi {
                intents.push(Intent::BankOp {
                    planet_id: home_pid.clone(),
                    op: BankOpKind::Repay,
                    amount: to_money(pay),
                });
            }
        } else if bank_s > 0.80 && cash_f > safety_cash_floor * 2.2 {
            intents.push(Intent::BankOp {
                planet_id: home_pid.clone(),
                op: BankOpKind::Deposit,
                amount: to_money((cash_f - safety_cash_floor * 1.5) * 0.25),
            });
        } else if (bank_s < -0.60 || cash_f < safety_cash_floor * 0.7) && savings_f > 10.0 {
            intents.push(Intent::BankOp {
                planet_id: home_pid.clone(),
                op: BankOpKind::Withdraw,
                amount: to_money(savings_f * 0.5),
            });
        } else if debt_f < 5.0 * cpi
            && !debt_overdue
            && cash_f < safety_cash_floor * 0.45
            && eff_risk > 0.10
            && rate_bps < 1100
        {
            let borrow_amt = (safety_cash_floor * 0.6).min(600.0 * cpi);
            if borrow_amt > 25.0 * cpi {
                intents.push(Intent::BankOp {
                    planet_id: home_pid.clone(),
                    op: BankOpKind::Borrow,
                    amount: to_money(borrow_amt),
                });
            }
        }
    }

    intents.truncate(MAX_INTENTS_PER_TICK);
    intents
}

#[allow(clippy::too_many_arguments)]
fn best_buildable_facility<F1, F2, F3>(
    snap: &WorldSnapshot,
    catalog: &ProductionCatalog,
    target_plot: &meridian_core::snapshot::PlotView,
    freed_slots: u32,
    salvage_bonus: &HashMap<String, u32>,
    reserved_mats: &HashMap<String, u32>,
    est_input_cost: &F1,
    est_output_value: &F2,
    company_total_stock: &F3,
    eff_hoard: f64,
    require_mats: bool,
    genome_civic_focus: f64,
    genome_heavy_focus: f64,
) -> Option<(String, f64)>
where
    F1: Fn(&str, &str) -> f64,
    F2: Fn(&str, &str) -> f64,
    F3: Fn(&str) -> u32,
{
    let p_ground = snap
        .planets
        .get(&target_plot.planet_id)
        .map(|p| &p.ground_store);
    let p_sid = format!("ST:{}", target_plot.planet_id);
    let mut build_ids: Vec<&String> = catalog.buildings.keys().collect();
    build_ids.sort();
    let comp_hash: u64 = snap
        .company
        .id
        .bytes()
        .fold(0u64, |acc, b| acc.wrapping_mul(131).wrapping_add(b as u64));

    build_ids
        .into_iter()
        .filter(|bt| {
            let bdef = &catalog.buildings[*bt];
            if bdef.storage_bonus > 0 {
                // Allow building a warehouse when ground storage on this planet is >= 80% full
                let need_storage = snap.planets.get(&target_plot.planet_id).is_some_and(|pv| {
                    pv.ground_storage_capacity > 0
                        && pv.ground_storage_used * 10 >= pv.ground_storage_capacity * 8
                });
                if !need_storage {
                    return false;
                }
            }
            let slots_ok =
                target_plot.used_slots.saturating_sub(freed_slots) + bdef.slots_used <= target_plot.capacity;
            let has_mats = if require_mats {
                bdef.build_cost.iter().all(|req| {
                    let raw_g = p_ground.and_then(|m| m.get(&req.item)).copied().unwrap_or(0);
                    let res = reserved_mats.get(&req.item).copied().unwrap_or(0);
                    let g = raw_g.saturating_sub(res);
                    let salv = salvage_bonus.get(&req.item).copied().unwrap_or(0);
                    g + salv >= req.qty
                })
            } else {
                // For planned builds, ensure inputs exist in the world and missing build mats are affordable
                let ready = snap
                    .supply_gap
                    .building_ready_tier
                    .get(*bt)
                    .copied()
                    .unwrap_or(false);
                if !ready {
                    return false;
                }
                let missing_cost: f64 = bdef
                    .build_cost
                    .iter()
                    .map(|req| {
                        let raw_g = p_ground.and_then(|m| m.get(&req.item)).copied().unwrap_or(0);
                        let missing = req.qty.saturating_sub(raw_g);
                        missing as f64 * est_input_cost(&p_sid, &req.item)
                    })
                    .sum();
                missing_cost <= from_money(snap.company.cash).max(0.0) * 0.65
            };
            let mod_val = target_plot.building_mods.get(*bt).copied().unwrap_or(1.0);
            slots_ok && mod_val > 0.0 && has_mats
        })
        .filter_map(|bt| {
            let bdef = &catalog.buildings[bt];
            if bdef.storage_bonus > 0 {
                let util = snap
                    .planets
                    .get(&target_plot.planet_id)
                    .map(|pv| {
                        pv.ground_storage_used as f64 / pv.ground_storage_capacity.max(1) as f64
                    })
                    .unwrap_or(0.0);
                return Some(((*bt).clone(), (util - 0.65).max(0.0) * 3.0));
            }
            let eff = target_plot.building_mods.get(bt).copied().unwrap_or(1.0);
            let target_planet = snap.planets.get(&target_plot.planet_id);
            let own_bt_cnt = snap
                .company
                .buildings
                .iter()
                .filter(|b| b.planet_id == target_plot.planet_id && b.building_type == *bt)
                .count() as u32;
            let build_capex: f64 = bdef
                .build_cost
                .iter()
                .map(|req| {
                    let salv = salvage_bonus.get(&req.item).copied().unwrap_or(0);
                    let net_q = req.qty.saturating_sub(salv);
                    net_q as f64 * est_input_cost(&p_sid, &req.item)
                })
                .sum::<f64>()
                .max(50.0);
            let bank_bps = target_planet.map(|p| p.bank_rate_bps as f64).unwrap_or(250.0);
            let r_tick = (bank_bps / 10_000.0 / 2400.0).max(0.00005);
            let best_rec_margin = catalog
                .recipes_by_building
                .get(bt)
                .into_iter()
                .flatten()
                .filter_map(|rid| catalog.recipes.get(rid))
                .filter(|r| r.enabled)
                .map(|r| {
                    let mut waste_req = 0u32;
                    let mut waste_avail = 0u32;
                    let runnable = r.inputs.iter().all(|inp| {
                        if catalog
                            .items
                            .get(&inp.item)
                            .is_some_and(|it| it.role == meridian_core::schema::ItemRole::Byproduct)
                        {
                            let avail = target_planet
                                .map(|p| {
                                    let b = p.byproduct_backlog.get(&inp.item).copied().unwrap_or(0);
                                    if inp.item == "waste" { b.max(p.waste_backlog) } else { b }
                                })
                                .unwrap_or(0);
                            waste_req += inp.qty;
                            waste_avail = waste_avail.saturating_add(avail);
                            avail >= inp.qty.saturating_mul(3).saturating_mul(own_bt_cnt + 1)
                        } else {
                            p_ground.and_then(|g| g.get(&inp.item)).copied().unwrap_or(0)
                                >= inp.qty
                                || snap
                                    .quotes
                                    .get(&p_sid)
                                    .and_then(|m| m.get(&inp.item))
                                    .and_then(|q| q.best_ask)
                                    .is_some()
                        }
                    });
                    let waste_util = if waste_req > 0 {
                        (waste_avail as f64 / (waste_req as f64 * 4.0 * (own_bt_cnt as f64 + 1.0)))
                            .clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let mut out_v = 0.0;
                    let mut all_glutted = !r.outputs.is_empty();
                    let p_depths = snap.depths.get(&p_sid);
                    let p_demands = snap.planets.get(&target_plot.planet_id).map(|p| &p.demands);
                    for o in &r.outputs {
                        let sat = o.qty.max(1) as f64 * 32.0 * eff_hoard;
                        let tot = company_total_stock(&o.item) as f64;
                        if tot < sat * 1.1 {
                            all_glutted = false;
                        }
                        let disc = if tot > sat { (sat / tot).clamp(0.1, 1.0) } else { 1.0 };
                        // Uniform output market absorption vs existing ask overhang across all products
                        let (bid_depth, ask_depth) = p_depths
                            .and_then(|m| m.get(&o.item))
                            .map(|(bids, asks)| {
                                (
                                    bids.iter().map(|l| l.qty).sum::<u32>(),
                                    asks.iter().map(|l| l.qty).sum::<u32>(),
                                )
                            })
                            .unwrap_or((0, 0));
                        let city_dem = p_demands
                            .and_then(|d| d.get(&o.item))
                            .copied()
                            .unwrap_or(0);
                        let absorption =
                            (city_dem as f64 * 4.0) + (bid_depth as f64) + (o.qty.max(1) as f64 * 24.0);
                        let saturation_util =
                            (absorption / (absorption + ask_depth as f64)).clamp(0.15, 1.0);
                        out_v += o.qty as f64 * eff * est_output_value(&p_sid, &o.item) * disc * saturation_util;
                    }
                    out_v *= waste_util;
                    let in_v: f64 = r.labor_cost * snap.cpi.max(0.25)
                        + r.power_cost as f64 * est_input_cost(&p_sid, "power")
                        + r.inputs
                            .iter()
                            .filter(|i| i.item != "waste")
                            .map(|i| i.qty as f64 * est_input_cost(&p_sid, &i.item))
                            .sum::<f64>();
                    let op_margin = ((out_v - in_v) / in_v.max(1.0)).clamp(-1.0, 2.0);
                    let per_tick_profit = (out_v - in_v) / (r.cycle_ticks.max(1) as f64);
                    let pv_480 = per_tick_profit * (1.0 - (-r_tick * 480.0).exp()) / r_tick;
                    let npv_ratio = ((pv_480 - build_capex) / build_capex).clamp(-1.0, 3.0);
                    let irr_proxy = ((per_tick_profit * 240.0) / build_capex).clamp(-1.0, 2.5);
                    let m = if out_v < in_v {
                        op_margin
                    } else {
                        (npv_ratio * 0.55 + irr_proxy * 0.45).max(op_margin * 0.25)
                    };
                    let global_ready = snap
                        .supply_gap
                        .building_ready_tier
                        .get(bt)
                        .copied()
                        .unwrap_or(false);
                    if !runnable {
                        if global_ready { m - 0.25 } else { m - 5.0 }
                    } else if all_glutted {
                        -2.0
                    } else {
                        m
                    }
                })
                .fold(f64::NEG_INFINITY, f64::max);
            let global_bt_cnt = snap.supply_gap.building_counts.get(bt).copied().unwrap_or(0);
            let is_ready = snap
                .supply_gap
                .building_ready_tier
                .get(bt)
                .copied()
                .unwrap_or(false);
            let max_out_vacancy = catalog
                .recipes_by_building
                .get(bt)
                .into_iter()
                .flatten()
                .filter_map(|rid| catalog.recipes.get(rid))
                .filter(|r| r.enabled)
                .flat_map(|r| r.outputs.iter())
                .map(|o| snap.supply_gap.item_vacancy.get(&o.item).copied().unwrap_or(0.0))
                .fold(0.0f64, f64::max);

            let crowding_factor = 1.0 / (1.0 + global_bt_cnt as f64 * 0.25);
            let vacancy_bonus = max_out_vacancy * crowding_factor * (if is_ready { 3.5 } else { 0.4 });
            let is_civic_bld = catalog
                .recipes_by_building
                .get(bt)
                .into_iter()
                .flatten()
                .filter_map(|rid| catalog.recipes.get(rid))
                .filter(|r| r.enabled)
                .flat_map(|r| r.outputs.iter())
                .any(|o| {
                    catalog
                        .items
                        .get(&o.item)
                        .is_some_and(|it| it.role == meridian_core::schema::ItemRole::PlanetSupply)
                });
            let is_heavy_bld = catalog
                .recipes_by_building
                .get(bt)
                .into_iter()
                .flatten()
                .filter_map(|rid| catalog.recipes.get(rid))
                .filter(|r| r.enabled)
                .flat_map(|r| r.outputs.iter())
                .any(|o| {
                    catalog.items.get(&o.item).is_some_and(|it| {
                        matches!(
                            it.role,
                            meridian_core::schema::ItemRole::FactoryConsume
                                | meridian_core::schema::ItemRole::Capital
                        )
                    })
                });
            let niche_bonus = (if is_civic_bld { genome_civic_focus * 0.8 } else { 0.0 })
                + (if is_heavy_bld { genome_heavy_focus * 0.8 } else { 0.0 });
            let bt_hash = bt.bytes().fold(0u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64));
            let diversity_jitter = (((comp_hash ^ bt_hash) % 17) as f64) * 0.015 * crowding_factor;
            let total_score = best_rec_margin + vacancy_bonus + niche_bonus + diversity_jitter;
            if best_rec_margin > -0.5 || (is_ready && max_out_vacancy > 0.5) {
                Some(((*bt).clone(), total_score))
            } else {
                None
            }
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
}
