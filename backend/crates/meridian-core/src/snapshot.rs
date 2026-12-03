//! Read-only WorldSnapshot exported identically to QuickJS Game API and free-play NPC brains.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

mod arc_serde {
    use std::sync::Arc;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S, T>(val: &Arc<T>, s: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize,
    {
        T::serialize(val.as_ref(), s)
    }

    pub fn deserialize<'de, D, T>(d: D) -> Result<Arc<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        T::deserialize(d).map(Arc::new)
    }
}

use crate::exchange::{DepthLevel, MarketQuote, Order};
use crate::logistics::ShipSize;
use crate::types::{
    BuildingId, BuildingTypeId, CompanyId, ItemId, ListingId, Money, PlanetId, PlotId,
    ProfessionId, RecipeId, SlotId, StationId,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteView {
    pub id: u64,
    pub plot_id: PlotId,
    pub planet_id: PlanetId,
    pub building_type: BuildingTypeId,
    pub finish_tick: u64,
    pub ticks_remaining: u64,
}

fn default_tier_one() -> u8 {
    1
}
fn default_full_durability() -> f64 {
    100.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildingView {
    pub id: BuildingId,
    pub building_type: BuildingTypeId,
    pub plot_id: PlotId,
    pub planet_id: PlanetId,
    #[serde(default = "default_tier_one")]
    pub tier: u8,
    #[serde(default = "default_full_durability")]
    pub durability: f64,
    pub efficiency: f64,
    pub recipe_id: RecipeId,
    pub active: bool,
    pub progress: u32,
    pub cycle_ticks: u32,
    #[serde(default)]
    pub idle_ticks: u32,
    #[serde(default)]
    pub stall_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlotView {
    pub id: PlotId,
    pub slot_id: SlotId,
    pub planet_id: PlanetId,
    pub lat: f64,
    pub lon: f64,
    pub terrain_name: String,
    pub capacity: u32,
    pub used_slots: u32,
    pub building_mods: HashMap<BuildingTypeId, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipView {
    pub id: u64,
    pub size: ShipSize,
    pub capacity: u32,
    pub durability: f64,
    pub location: String,
    #[serde(default)]
    pub destination: Option<String>,
    pub busy_until: u64,
    pub is_busy: bool,
    #[serde(default)]
    pub fuel: u32,
    #[serde(default)]
    pub fuel_capacity: u32,
    pub cargo: HashMap<ItemId, u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandListingView {
    pub listing_id: ListingId,
    pub plot_id: PlotId,
    pub slot_id: SlotId,
    pub seller_id: String,
    pub ask_price: Money,
    pub terrain_name: String,
    pub lat: f64,
    pub lon: f64,
    pub capacity: u32,
    pub used_slots: u32,
    pub building_mods: HashMap<BuildingTypeId, f64>,
    pub buildings: Vec<BuildingTypeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicLandTileView {
    pub slot_id: SlotId,
    pub planet_id: PlanetId,
    pub lat: f64,
    pub lon: f64,
    pub terrain_name: String,
    pub capacity: u32,
    pub used_slots: u32,
    pub building_mods: HashMap<BuildingTypeId, f64>,
    pub status: String, // "city" | "unclaimed" | "listed" | "owned"
    pub is_city: bool,
    pub city_name: Option<String>,
    pub owner_id: Option<CompanyId>,
    pub owner_name: Option<String>,
    pub is_player_owner: bool,
    pub plot_id: Option<PlotId>,
    pub listing_id: Option<ListingId>,
    pub price: Option<Money>,
    pub buildings: Vec<BuildingTypeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StarSystemView {
    pub id: String,
    pub name: String,
    pub star_class: String,
    pub luminosity: f64,
    pub x: f64,
    pub y: f64,
    pub hub_station_id: StationId,
    pub hub_orbit_radius: f64,
    pub hub_orbit_days: f64,
    pub hub_orbit_angle: f64,
}

fn default_snapshot_system_id() -> String {
    "S1".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanetView {
    pub id: PlanetId,
    #[serde(default = "default_snapshot_system_id")]
    pub system_id: String,
    #[serde(default)]
    pub station_id: StationId,
    pub name: String,
    pub wealth_tier: u8,
    pub prosperity: f64,
    pub population: f64,
    pub gravity: f64,
    #[serde(default)]
    pub habitability: f64,
    pub waste_backlog: u32,
    #[serde(default)]
    pub byproduct_backlog: HashMap<ItemId, u32>,
    pub primary_land_price: Option<Money>,
    #[serde(with = "arc_serde")]
    pub land_listings: Arc<Vec<LandListingView>>,
    pub bank_rate_bps: u32,
    pub ground_store: HashMap<ItemId, u32>,
    #[serde(default)]
    pub ground_storage_used: u32,
    #[serde(default)]
    pub ground_storage_capacity: u32,
    pub station_store: HashMap<ItemId, u32>,
    #[serde(with = "arc_serde")]
    pub demands: Arc<HashMap<ItemId, u32>>,
    #[serde(default, with = "arc_serde")]
    pub last_bought: Arc<HashMap<ItemId, u32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfView {
    pub id: CompanyId,
    pub name: String,
    pub profession: ProfessionId,
    pub home_planet_id: PlanetId,
    pub cash: Money,
    pub savings: Money,
    pub debt: Money,
    #[serde(default)]
    pub debt_due_tick: Option<u64>,
    pub plots: Vec<PlotView>,
    pub buildings: Vec<BuildingView>,
    #[serde(default)]
    pub sites: Vec<SiteView>,
    pub ships: Vec<ShipView>,
    pub station_stores: HashMap<StationId, HashMap<ItemId, u32>>,
    #[serde(default)]
    pub station_storage_used: HashMap<StationId, u32>,
    #[serde(default)]
    pub station_storage_capacities: HashMap<StationId, u32>,
    #[serde(default)]
    pub land_tax_per_tick: Money,
    #[serde(default)]
    pub tax_alerts: Vec<String>,
    pub open_orders: Vec<Order>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShipCountsView {
    pub small: u32,
    pub medium: u32,
    pub large: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicCompanySummary {
    pub id: CompanyId,
    pub name: String,
    pub is_player: bool,
    pub home_planet_id: PlanetId,
    pub net_liquid: Money,
    pub plots_count: usize,
    pub buildings_count: usize,
    pub open_orders_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicCompanyPlotView {
    pub planet_id: PlanetId,
    pub slot_id: SlotId,
    pub plot_id: Option<PlotId>,
    pub lat: f64,
    pub lon: f64,
    pub terrain_name: String,
    pub capacity: u32,
    pub used_slots: u32,
    pub status: String, // "owned" | "listed"
    pub listing_id: Option<ListingId>,
    pub price: Option<Money>,
    pub buildings: Vec<BuildingTypeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicCompanyDetail {
    pub id: CompanyId,
    pub name: String,
    pub is_player: bool,
    pub home_planet_id: PlanetId,
    pub net_liquid: Money,
    pub plots_count: usize,
    pub buildings_count: usize,
    pub building_counts: BTreeMap<BuildingTypeId, u32>,
    pub plots: Vec<PublicCompanyPlotView>,
    pub open_orders_count: usize,
    pub open_orders: Vec<Order>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SupplyGapSummary {
    /// Total built + under-construction count per building type across the world.
    pub building_counts: HashMap<BuildingTypeId, u32>,
    /// Global vacancy/scarcity score per item (0.0..=2.0).
    pub item_vacancy: HashMap<ItemId, f64>,
    /// Whether at least one enabled recipe of this building has all non-byproduct inputs produced or on market.
    pub building_ready_tier: HashMap<BuildingTypeId, bool>,
}

#[derive(Debug, Clone)]
pub struct SharedSnapshot {
    pub quotes: Arc<HashMap<StationId, HashMap<ItemId, MarketQuote>>>,
    pub depths: Arc<HashMap<StationId, HashMap<ItemId, (Vec<DepthLevel>, Vec<DepthLevel>)>>>,
    pub all_orders: Arc<Vec<Order>>,
    pub open_orders_by_owner: HashMap<CompanyId, Vec<Order>>,
    pub systems: Arc<HashMap<String, StarSystemView>>,
    pub station_systems: Arc<HashMap<StationId, (String, Option<PlanetId>)>>,
    pub planet_templates: Vec<(PlanetId, StationId, PlanetView)>,
    pub public_tiles_by_planet: Arc<HashMap<PlanetId, Vec<PublicLandTileView>>>,
    pub public_companies: Arc<Vec<PublicCompanySummary>>,
    pub routes: Arc<HashMap<String, HashMap<String, (u32, u32)>>>,
    pub npc_plot_cap_reached: std::collections::HashSet<PlanetId>,
    pub station_storage_capacities: HashMap<StationId, u32>,
    pub empty_depths: Arc<HashMap<StationId, HashMap<ItemId, (Vec<DepthLevel>, Vec<DepthLevel>)>>>,
    pub empty_orders: Arc<Vec<Order>>,
    pub empty_companies: Arc<Vec<PublicCompanySummary>>,
    pub supply_gap: Arc<SupplyGapSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldSnapshot {
    pub tick: u64,
    pub cpi: f64,
    pub company: SelfView,
    #[serde(default, with = "arc_serde")]
    pub systems: Arc<HashMap<String, StarSystemView>>,
    #[serde(default, with = "arc_serde")]
    pub station_systems: Arc<HashMap<StationId, (String, Option<PlanetId>)>>,
    pub planets: HashMap<PlanetId, PlanetView>,
    #[serde(with = "arc_serde")]
    pub quotes: Arc<HashMap<StationId, HashMap<ItemId, MarketQuote>>>,
    #[serde(with = "arc_serde")]
    pub depths: Arc<HashMap<StationId, HashMap<ItemId, (Vec<DepthLevel>, Vec<DepthLevel>)>>>,
    #[serde(with = "arc_serde")]
    pub orders: Arc<Vec<Order>>,
    #[serde(with = "arc_serde")]
    pub routes: Arc<HashMap<String, HashMap<String, (u32, u32)>>>,
    #[serde(default, skip_serializing, with = "arc_serde")]
    pub public_tiles: Arc<HashMap<PlanetId, Vec<PublicLandTileView>>>,
    #[serde(default, skip_serializing, with = "arc_serde")]
    pub public_companies: Arc<Vec<PublicCompanySummary>>,
    #[serde(default, skip_serializing, with = "arc_serde")]
    pub supply_gap: Arc<SupplyGapSummary>,
}

impl WorldSnapshot {
    pub fn route_cost(&self, from: &str, to: &str) -> Option<(u32, u32)> {
        self.routes.get(from).and_then(|m| m.get(to)).copied()
    }

    /// Assemble public intelligence detail for `company_id` from snapshot public views.
    /// Intentionally excludes private financials (`cash`/`savings`/`debt`), inventories,
    /// active recipes/idle state, and live ship routes/cargo.
    pub fn public_company_detail(&self, company_id: &str) -> Option<PublicCompanyDetail> {
        let summary = self.public_companies.iter().find(|c| c.id == company_id)?;
        let mut plots: Vec<PublicCompanyPlotView> = self
            .public_tiles
            .values()
            .flat_map(|tiles| tiles.iter())
            .filter(|t| t.owner_id.as_deref() == Some(company_id))
            .map(|t| PublicCompanyPlotView {
                planet_id: t.planet_id.clone(),
                slot_id: t.slot_id,
                plot_id: t.plot_id,
                lat: t.lat,
                lon: t.lon,
                terrain_name: t.terrain_name.clone(),
                capacity: t.capacity,
                used_slots: t.used_slots,
                status: t.status.clone(),
                listing_id: t.listing_id,
                price: t.price,
                buildings: t.buildings.clone(),
            })
            .collect();
        plots.sort_by(|a, b| {
            a.planet_id
                .cmp(&b.planet_id)
                .then_with(|| a.slot_id.cmp(&b.slot_id))
        });

        let mut building_counts: BTreeMap<BuildingTypeId, u32> = BTreeMap::new();
        for p in &plots {
            for b in &p.buildings {
                *building_counts.entry(b.clone()).or_insert(0) += 1;
            }
        }

        let mut open_orders: Vec<Order> = self
            .orders
            .iter()
            .filter(|o| o.owner_id == company_id)
            .cloned()
            .collect();
        open_orders.sort_by(|a, b| {
            a.station_id
                .cmp(&b.station_id)
                .then_with(|| a.item_id.cmp(&b.item_id))
                .then_with(|| a.order_id.cmp(&b.order_id))
        });

        Some(PublicCompanyDetail {
            id: summary.id.clone(),
            name: summary.name.clone(),
            is_player: summary.is_player,
            home_planet_id: summary.home_planet_id.clone(),
            net_liquid: summary.net_liquid,
            plots_count: summary.plots_count,
            buildings_count: summary.buildings_count,
            building_counts,
            plots,
            open_orders_count: open_orders.len(),
            open_orders,
        })
    }

    /// Resolve the trade hub station serving a given planet (or the company's home planet).
    pub fn hub_for_planet(&self, planet_id: &str) -> &str {
        if let Some(p) = self.planets.get(planet_id) {
            if let Some(sys) = self.systems.get(&p.system_id) {
                return sys.hub_station_id.as_str();
            }
        }
        self.systems
            .values()
            .next()
            .map(|s| s.hub_station_id.as_str())
            .unwrap_or("ST:HUB")
    }

    /// Resolve the company's home system trade hub station (defaults to `ST:HUB`).
    pub fn home_hub_id(&self) -> &str {
        self.hub_for_planet(&self.company.home_planet_id)
    }
}
