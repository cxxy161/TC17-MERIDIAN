//! Core primitives, fixed-point money, player-script return codes, and unified Intents.

use serde::{Deserialize, Serialize};

/// Fixed-point currency unit: 10_000 == 1.0000 credit (eliminates floating-point ledger drift).
pub type Money = i64;
pub const MONEY_SCALE: i64 = 10_000;

/// Trade station fee in basis points (50 bps = 0.50%).
pub const TRADE_FEE_BPS: u32 = 50;

/// Safety limits matching docs/PROTOCOL.md.
pub const MAX_INTENTS_PER_TICK: usize = 32;
pub const MAX_ACTIVE_ORDERS_PER_COMPANY: usize = 64;
/// Hard cap on a single order quantity, keeping `qty * price` inside i64 for any admissible price.
pub const MAX_ORDER_QTY: u32 = 10_000;

/// Width of the admissible unit-price band around the reference price (100x ref).
pub const PRICE_BAND_MULTIPLIER: i128 = 100;

/// Planet bank credit & overdue recovery constants.
pub const LOAN_TERM_TICKS: u64 = 360;
pub const OVERDUE_GARNISH_BPS: u32 = 2_500; // 25% of sales proceeds seized when overdue
pub const BANK_MIN_RESERVE_BPS: u32 = 2_500; // keep >=25% of deposits liquid in reserves

/// Checked `qty * price` evaluated in 128-bit space and converted back to `Money`.
///
/// Returns `None` when the product is non-positive or does not fit into `i64`, so callers can
/// reject the intent instead of silently truncating/wrapping a balance into existence.
pub fn checked_notional(qty: u32, price: Money) -> Option<Money> {
    if qty == 0 || price <= 0 {
        return None;
    }
    let product = (qty as i128).checked_mul(price as i128)?;
    if product <= 0 || product > i64::MAX as i128 {
        return None;
    }
    Some(product as Money)
}

/// Upper bound of the admissible unit-price band: `ref_price * 100`.
///
/// `ref_price` is already fixed-point `Money` (credits x `MONEY_SCALE`); multiplying by
/// `MONEY_SCALE` a second time would silently widen the band to 1,000,000x the reference.
/// A non-positive reference falls back to a 1-credit floor; the result is capped at 1,000,000
/// credits (defence against a poisoned `last_trade_price` ratcheting the band) and finally
/// clamped so that `MAX_ORDER_QTY * price` can never overflow `i64`.
pub fn price_band_max(ref_price: Money) -> Money {
    let base = ref_price.max(MONEY_SCALE) as i128;
    let cap = base.saturating_mul(PRICE_BAND_MULTIPLIER);
    let absolute_cap = 1_000_000i128.saturating_mul(MONEY_SCALE as i128);
    let hard_cap = (i64::MAX as i128) / (MAX_ORDER_QTY as i128);
    cap.min(absolute_cap).min(hard_cap) as Money
}

/// True when `price` lies inside `[1, price_band_max(ref_price)]`.
pub fn price_in_band(price: Money, ref_price: Money) -> bool {
    price > 0 && price <= price_band_max(ref_price)
}

#[inline]
pub fn to_money(credits: f64) -> Money {
    if !credits.is_finite() {
        return 0;
    }
    (credits * MONEY_SCALE as f64).round() as Money
}

#[inline]
pub fn from_money(m: Money) -> f64 {
    m as f64 / MONEY_SCALE as f64
}

#[inline]
pub fn bps_of(amount: Money, bps: u32) -> Money {
    if amount <= 0 || bps == 0 {
        return 0;
    }
    ((amount as i128 * bps as i128) / 10_000) as Money
}

/// 玩家脚本写方法的返回码：0 成功，负数为错误码。
pub type RetCode = i32;
pub const OK: RetCode = 0;
pub const ERR_NOT_OWNER: RetCode = -1;
pub const ERR_NO_PATH: RetCode = -2;
pub const ERR_BUSY: RetCode = -4;
pub const ERR_NOT_FOUND: RetCode = -5;
pub const ERR_NOT_ENOUGH_RESOURCES: RetCode = -6;
pub const ERR_INVALID_TARGET: RetCode = -7;
pub const ERR_FULL: RetCode = -8;
pub const ERR_NOT_IN_RANGE: RetCode = -9;
pub const ERR_INVALID_ARGS: RetCode = -10;
pub const ERR_NOT_ENOUGH_CREDITS: RetCode = -14;

pub type ItemId = String;
pub type BuildingTypeId = String;
pub type RecipeId = String;
pub type ProfessionId = String;
pub type PlanetId = String;
pub type StationId = String;
pub type LocationId = String;
pub type CompanyId = String;
pub type OrderId = u64;
pub type PlotId = u64;
pub type SlotId = u32;
pub type BuildingId = u64;
pub type ShipId = u64;
pub type ListingId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BankOpKind {
    Deposit,
    Withdraw,
    Borrow,
    Repay,
}

/// 引擎落账阶段被拒绝的意图回执（同步曾返回 OK，但在确定性结算阶段因并发竞争或状态变更失败）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedIntent {
    pub intent_index: usize,
    pub action: String,
    pub target: String,
    pub code: RetCode,
    pub reason: String,
}

/// Unified action protocol shared identically by QuickJS players and free-play NPCs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Intent {
    CreateOrder {
        station_id: StationId,
        side: OrderSide,
        item_id: ItemId,
        qty: u32,
        /// Limit unit price in fixed-point Money.
        price: Money,
    },
    CancelOrder {
        order_id: OrderId,
    },
    DealOrder {
        order_id: OrderId,
        amount: u32,
    },
    SetRecipe {
        building_id: BuildingId,
        recipe_id: RecipeId,
    },
    ToggleBuilding {
        building_id: BuildingId,
        active: bool,
    },
    BuildFacility {
        plot_id: PlotId,
        building_type: BuildingTypeId,
    },
    DemolishFacility {
        plot_id: PlotId,
        building_id: BuildingId,
    },
    RepairBuilding {
        building_id: BuildingId,
    },
    BuyPlot {
        planet_id: PlanetId,
        slot_id: Option<SlotId>,
        listing_id: Option<ListingId>,
    },
    ListLand {
        plot_id: PlotId,
        price: Money,
    },
    CancelLandListing {
        plot_id: PlotId,
    },
    DispatchShip {
        ship_id: ShipId,
        from: LocationId,
        to: LocationId,
        cargo: Vec<(ItemId, u32)>,
    },
    RescueShip {
        ship_id: ShipId,
        from: LocationId,
        to: LocationId,
    },
    RefuelShip {
        ship_id: ShipId,
        amount: Option<u32>,
    },
    RepairShip {
        ship_id: ShipId,
    },
    DeployShip {
        location: LocationId,
        ship_type: ItemId,
        qty: u32,
    },
    PackShip {
        ship_id: ShipId,
    },
    BankOp {
        planet_id: PlanetId,
        op: BankOpKind,
        amount: Money,
    },
}
