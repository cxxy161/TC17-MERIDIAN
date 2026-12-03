//! Independent NPC Fleet & Logistics Subsystem.
//!
//! Separates ship lifecycle, maintenance (`RepairShip < 10.0`, fuel tank management),
//! extensible `ShipTask` state machine, and Profit/Tick coupled cargo dispatch from
//! `npc.rs` while sharing the tick's `loc_used_this_tick` ledger and factory/market signals.

use std::collections::HashMap;

use meridian_core::{
    from_money, snapshot::ShipView, Intent, ItemRole, ProductionCatalog, WorldSnapshot,
    MAX_INTENTS_PER_TICK,
};
use serde::{Deserialize, Serialize};

use crate::npc::{dot, NpcGenome};

/// Extensible per-ship task state for short-term tactical execution and future ship roles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ShipTask {
    Idle,
    Move {
        to: String,
    },
    Transport {
        from: String,
        to: String,
        item_hint: String,
    },
    Trade {
        buy_station: String,
        sell_station: String,
        item: String,
    },
    Refuel {
        target: String,
    },
}

impl Default for ShipTask {
    fn default() -> Self {
        Self::Idle
    }
}

pub struct FleetContext<'a> {
    pub snap: &'a WorldSnapshot,
    pub catalog: &'a ProductionCatalog,
    pub genome: &'a NpcGenome,
    pub home_pid: &'a str,
    pub home_sid: &'a str,
    pub home_hub: &'a str,
    pub home_sys: &'a str,
    pub fuel_item: Option<&'a str>,
    pub repair_item: Option<&'a str>,
    pub needed_items: &'a HashMap<String, u32>,
    pub internal_values: &'a HashMap<String, f64>,
    pub shipping_pressure: f64,
}

/// Dispatch fleet maintenance, refueling, and profit/tick coupled cargo routes.
pub fn run_fleet_tasks(
    ctx: &FleetContext<'_>,
    ship_tasks: &mut HashMap<u64, ShipTask>,
    loc_used_this_tick: &mut HashMap<(String, String), u32>,
    intents: &mut Vec<Intent>,
) {
    let mut candidate_nodes: Vec<String> = vec![
        ctx.home_pid.to_string(),
        ctx.home_sid.to_string(),
        ctx.home_hub.to_string(),
    ];
    for (pid, pv) in &ctx.snap.planets {
        if pid != ctx.home_pid && pv.system_id == ctx.home_sys {
            candidate_nodes.push(format!("ST:{pid}"));
        }
    }

    // Sort ships so larger capacity ships claim the highest-value routes first.
    let mut ships: Vec<&ShipView> = ctx.snap.company.ships.iter().collect();
    ships.sort_by(|a, b| b.capacity.cmp(&a.capacity).then_with(|| a.id.cmp(&b.id)));

    for ship in ships {
        if intents.len() >= MAX_INTENTS_PER_TICK {
            break;
        }
        if ship.is_busy {
            continue;
        }

        let loc_is_st = ship.location.starts_with("ST:");
        let loc_store = if loc_is_st {
            ctx.snap.company.station_stores.get(&ship.location)
        } else {
            ctx.snap.planets.get(&ship.location).map(|p| &p.ground_store)
        };

        let avail_at_loc = |it: &str, raw: u32, used_map: &HashMap<(String, String), u32>| -> u32 {
            let used = used_map
                .get(&(ship.location.clone(), it.to_string()))
                .copied()
                .unwrap_or(0);
            raw.saturating_sub(used)
        };

        // 1. Hardcoded Repair Threshold: mandatory < 10.0, opportunistic < 20.0 when parts are on-site.
        let rep_need = ship.size.repair_cost();
        let rep_qty = ctx
            .repair_item
            .and_then(|rit| {
                loc_store
                    .and_then(|s| s.get(rit))
                    .copied()
                    .map(|r| avail_at_loc(rit, r, loc_used_this_tick))
            })
            .unwrap_or(0);
        if (ship.durability < 10.0 || (ship.durability < 20.0 && rep_qty >= rep_need))
            && rep_qty >= rep_need
        {
            if let Some(rit) = ctx.repair_item {
                *loc_used_this_tick
                    .entry((ship.location.clone(), rit.to_string()))
                    .or_insert(0) += rep_need;
            }
            ship_tasks.insert(ship.id, ShipTask::Idle);
            intents.push(Intent::RepairShip { ship_id: ship.id });
            continue;
        }

        let Some(src_store) = loc_store else {
            continue;
        };

        // 2. Fuel Tank Refuel: keep ships topped up whenever fuel is on-site or in local planet<->station pool.
        let (fuel_have_local, fuel_have_paired, paired_node) = match ctx.fuel_item {
            Some(fit) => {
                let local = src_store
                    .get(fit)
                    .copied()
                    .map(|r| avail_at_loc(fit, r, loc_used_this_tick))
                    .unwrap_or(0);
                if !loc_is_st {
                    let orb_sid = ctx
                        .snap
                        .planets
                        .get(&ship.location)
                        .map(|p| p.station_id.clone())
                        .unwrap_or_else(|| format!("ST:{}", ship.location));
                    let raw_orb = ctx
                        .snap
                        .company
                        .station_stores
                        .get(&orb_sid)
                        .and_then(|m| m.get(fit))
                        .copied()
                        .unwrap_or(0);
                    let used_orb = loc_used_this_tick
                        .get(&(orb_sid.clone(), fit.to_string()))
                        .copied()
                        .unwrap_or(0);
                    (local, raw_orb.saturating_sub(used_orb), Some(orb_sid))
                } else if let Some(pid) = ship.location.strip_prefix("ST:").filter(|pid| ctx.snap.planets.contains_key(*pid)) {
                    let raw_g = ctx
                        .snap
                        .planets
                        .get(pid)
                        .and_then(|p| p.ground_store.get(fit))
                        .copied()
                        .unwrap_or(0);
                    let used_g = loc_used_this_tick
                        .get(&(pid.to_string(), fit.to_string()))
                        .copied()
                        .unwrap_or(0);
                    (local, raw_g.saturating_sub(used_g), Some(pid.to_string()))
                } else {
                    (local, 0, None)
                }
            }
            None => (u32::MAX, 0, None),
        };
        let fuel_have = fuel_have_local.saturating_add(fuel_have_paired);
        if ship.fuel < ship.fuel_capacity && fuel_have > 0 {
            let need = ship.fuel_capacity.saturating_sub(ship.fuel).min(fuel_have);
            if need > 0 {
                if let Some(fit) = ctx.fuel_item {
                    let take_local = fuel_have_local.min(need);
                    let take_paired = need - take_local;
                    if take_local > 0 {
                        *loc_used_this_tick
                            .entry((ship.location.clone(), fit.to_string()))
                            .or_insert(0) += take_local;
                    }
                    if take_paired > 0 {
                        if let Some(pnode) = paired_node {
                            *loc_used_this_tick
                                .entry((pnode, fit.to_string()))
                                .or_insert(0) += take_paired;
                        }
                    }
                }
                ship_tasks.insert(
                    ship.id,
                    ShipTask::Refuel {
                        target: ship.location.clone(),
                    },
                );
                intents.push(Intent::RefuelShip {
                    ship_id: ship.id,
                    amount: Some(need),
                });
                continue;
            }
        }

        let adj_fuel_req = |base_f: u32, from: &str, to: &str| -> u32 {
            let is_surface_hop =
                from.strip_prefix("ST:") == Some(to) || to.strip_prefix("ST:") == Some(from);
            if is_surface_hop {
                base_f.saturating_mul(ship.size.launch_fuel())
            } else {
                // +1 fuel buffer against orbital drift
                base_f.saturating_add(1)
            }
        };

        // Algorithmic anti-stranding invariant for ALL moves:
        // Never move to `dest` unless `dest` has local/paired fuel OR ship retains enough fuel to reach a fueled node.
        let node_fuel_pool = |node: &str| -> u32 {
            let Some(fit) = ctx.fuel_item else {
                return u32::MAX;
            };
            if let Some(pid) = node.strip_prefix("ST:") {
                let st_f = ctx
                    .snap
                    .company
                    .station_stores
                    .get(node)
                    .and_then(|m| m.get(fit))
                    .copied()
                    .unwrap_or(0);
                let g_f = ctx
                    .snap
                    .planets
                    .get(pid)
                    .and_then(|p| p.ground_store.get(fit))
                    .copied()
                    .unwrap_or(0);
                st_f.saturating_add(g_f)
            } else {
                let g_f = ctx
                    .snap
                    .planets
                    .get(node)
                    .and_then(|p| p.ground_store.get(fit))
                    .copied()
                    .unwrap_or(0);
                let sid = ctx
                    .snap
                    .planets
                    .get(node)
                    .map(|p| p.station_id.as_str())
                    .unwrap_or(ctx.home_sid);
                let st_f = ctx
                    .snap
                    .company
                    .station_stores
                    .get(sid)
                    .and_then(|m| m.get(fit))
                    .copied()
                    .unwrap_or(0);
                g_f.saturating_add(st_f)
            }
        };
        let min_escape_fuel_from = |dest: &str| -> u32 {
            if ctx.fuel_item.is_none() || node_fuel_pool(dest) >= ship.size.launch_fuel().max(2) {
                return 0;
            }
            let mut min_ret: Option<u32> = None;
            for safe in &candidate_nodes {
                if safe == dest || node_fuel_pool(safe) == 0 {
                    continue;
                }
                if let Some((_, bf)) = ctx.snap.route_cost(dest, safe) {
                    let req = adj_fuel_req(bf, dest, safe);
                    min_ret = Some(min_ret.map_or(req, |cur| cur.min(req)));
                }
            }
            if let Some(r) = min_ret {
                return r;
            }
            if dest != ctx.home_sid {
                if let Some((_, bf)) = ctx.snap.route_cost(dest, ctx.home_sid) {
                    return adj_fuel_req(bf, dest, ctx.home_sid);
                }
            }
            if !dest.starts_with("ST:") {
                let orb = format!("ST:{dest}");
                if let Some((_, bf)) = ctx.snap.route_cost(dest, &orb) {
                    return adj_fuel_req(bf, dest, &orb);
                }
            }
            2
        };

        // Emergency shuttle when durability < 10.0 and parts exist at home planet/station.
        if ship.durability < 10.0 {
            let mut repair_dest: Option<(&str, u32)> = None;
            if let Some(rit) = ctx.repair_item {
                let home_g_rep = ctx
                    .snap
                    .planets
                    .get(ctx.home_pid)
                    .and_then(|p| p.ground_store.get(rit))
                    .copied()
                    .unwrap_or(0);
                let home_st_rep = ctx
                    .snap
                    .company
                    .station_stores
                    .get(ctx.home_sid)
                    .and_then(|m| m.get(rit))
                    .copied()
                    .unwrap_or(0);
                if ship.location != ctx.home_pid && home_g_rep >= rep_need {
                    if let Some((_, bf)) = ctx.snap.route_cost(&ship.location, ctx.home_pid) {
                        let f = adj_fuel_req(bf, &ship.location, ctx.home_pid);
                        let esc = min_escape_fuel_from(ctx.home_pid);
                        if ship.fuel >= f + esc {
                            repair_dest = Some((ctx.home_pid, f));
                        }
                    }
                } else if ship.location == ctx.home_pid && home_st_rep >= rep_need {
                    if let Some((_, bf)) = ctx.snap.route_cost(&ship.location, ctx.home_sid) {
                        let f = adj_fuel_req(bf, &ship.location, ctx.home_sid);
                        let esc = min_escape_fuel_from(ctx.home_sid);
                        if ship.fuel >= f + esc {
                            repair_dest = Some((ctx.home_sid, f));
                        }
                    }
                }
            }
            if let Some((dest, _)) = repair_dest {
                ship_tasks.insert(
                    ship.id,
                    ShipTask::Move {
                        to: dest.to_string(),
                    },
                );
                intents.push(Intent::DispatchShip {
                    ship_id: ship.id,
                    from: ship.location.clone(),
                    to: dest.to_string(),
                    cargo: Vec::new(),
                });
                continue;
            }
        }

        // 3. Coupled Profit/Tick Route & Cargo Planner
        let src_sid = if loc_is_st {
            ship.location.clone()
        } else {
            format!("ST:{}", ship.location)
        };

        let mut best_route: Option<(&str, f64, Vec<(String, u32)>, ShipTask)> = None;
        for dest in &candidate_nodes {
            if dest == &ship.location {
                continue;
            }
            let Some((ticks, base_fuel_req)) = ctx.snap.route_cost(&ship.location, dest) else {
                continue;
            };
            let fuel_req = adj_fuel_req(base_fuel_req, &ship.location, dest);
            let dst_is_st = dest.starts_with("ST:");
            let escape_f = min_escape_fuel_from(dest);
            if ship.fuel < fuel_req + escape_f {
                continue;
            }
            let dst_sid = if dst_is_st {
                dest.clone()
            } else {
                format!("ST:{dest}")
            };

            let mut scored_cargo: Vec<(String, u32, f64)> = Vec::new();
            for (item_id, &raw_have) in src_store {
                let have = avail_at_loc(item_id, raw_have, loc_used_this_tick);
                if have == 0 || ctx.catalog.is_instant_item(item_id) {
                    continue;
                }
                let is_needed_home = ctx.needed_items.contains_key(item_id);
                let ref_p = ctx
                    .catalog
                    .items
                    .get(item_id)
                    .map(|i| i.ref_price * ctx.snap.cpi.max(0.25))
                    .unwrap_or(1.0);

                let dst_quote = ctx.snap.quotes.get(&dst_sid).and_then(|m| m.get(item_id));
                let dst_bid = dst_quote.and_then(|q| q.best_bid).map(from_money);
                let dst_last = dst_quote.map(|q| from_money(q.last_price)).unwrap_or(0.0);
                let internal_v = ctx.internal_values.get(item_id).copied().unwrap_or(ref_p);

                // Realizable value at destination in credits/unit
                let mut unit_gain = if dest == ctx.home_pid && is_needed_home {
                    // Bringing urgently needed factory inputs down to planet surface
                    internal_v.max(ref_p * 1.5)
                } else if !loc_is_st && dest == ctx.home_sid {
                    // Ground -> Orbital Station export: pure economic net margin (sell price - freight)
                    let market_p = dst_bid.unwrap_or_else(|| dst_last.max(internal_v));
                    let has_demand = ctx
                        .snap
                        .planets
                        .get(ctx.home_pid)
                        .and_then(|p| p.demands.get(item_id))
                        .copied()
                        .unwrap_or(0)
                        > 0;
                    let demand_boost = if has_demand { 1.45 } else { 1.0 };
                    let bid_boost = if dst_bid.is_some() { 1.25 } else { 0.85 };
                    let is_critical_supply = (ctx.fuel_item == Some(item_id.as_str())
                        || ctx.repair_item == Some(item_id.as_str()))
                        && dst_quote.and_then(|q| q.best_ask).is_none();
                    let supply_boost = if is_critical_supply { 1.85 } else { 1.0 };
                    let fi_str: &str = ctx.fuel_item.unwrap_or("fuel");
                    let fuel_p = ctx
                        .snap
                        .quotes
                        .get(ctx.home_sid)
                        .and_then(|m| m.get(fi_str))
                        .map(|q| from_money(q.last_price))
                        .unwrap_or(ref_p)
                        .max(0.05);
                    let ship_load = have.min(ship.capacity.max(1)).max(1) as f64;
                    let freight_per_unit = (fuel_req as f64 * fuel_p) / ship_load;
                    (market_p * demand_boost * bid_boost * supply_boost) - freight_per_unit
                } else if dest == ctx.home_hub && loc_is_st {
                    // Only export surplus non-needed items to Hub when Hub pays more than source
                    if is_needed_home {
                        continue;
                    }
                    let src_p = ctx
                        .snap
                        .quotes
                        .get(&src_sid)
                        .and_then(|m| m.get(item_id))
                        .map(|q| from_money(q.last_price))
                        .unwrap_or(ref_p);
                    let hub_bid = dst_bid.unwrap_or(0.0);
                    if hub_bid < src_p * 1.12 {
                        continue;
                    }
                    hub_bid - src_p
                } else if loc_is_st && dst_is_st {
                    // Inter-station arbitrage
                    let src_p = ctx
                        .snap
                        .quotes
                        .get(&src_sid)
                        .and_then(|m| m.get(item_id))
                        .map(|q| from_money(q.last_price))
                        .unwrap_or(ref_p);
                    let target_p = dst_bid.unwrap_or(0.0);
                    if target_p < src_p * 1.15 {
                        continue;
                    }
                    target_p - src_p
                } else {
                    continue;
                };

                let is_planet_supply = ctx
                    .catalog
                    .items
                    .get(item_id)
                    .is_some_and(|i| i.role == ItemRole::PlanetSupply);
                if is_planet_supply && !loc_is_st && dest == ctx.home_sid {
                    unit_gain *= 1.15;
                }

                let usable = have;
                if usable == 0 || unit_gain <= 0.01 {
                    continue;
                }

                // Log-scaled value + linear gain so high-price goods (e.g. rations=666) strictly beat 0.03 items
                let avail_ratio = (usable as f64 / ship.capacity.max(1) as f64).clamp(0.0, 1.0);
                let fuel_ratio = (fuel_req as f64 / ship.fuel.max(1) as f64).clamp(0.0, 1.0);
                let log_gain = (1.0 + unit_gain).ln();
                let w_score = dot(
                    &ctx.genome.logi_w,
                    &[log_gain, avail_ratio, fuel_ratio, 1.0],
                ) + unit_gain * 0.08 * (1.0 + ctx.shipping_pressure * 0.5);
                if w_score > 0.0 {
                    scored_cargo.push((item_id.to_string(), usable, w_score));
                }
            }

            scored_cargo.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));

            let mut rem_cap = ship.capacity;
            let mut pack: Vec<(String, u32)> = Vec::new();
            let mut total_score = 0.0;
            let mut top_item = String::new();
            for (it, avail_q, sc) in scored_cargo {
                if rem_cap == 0 {
                    break;
                }
                let take = avail_q.min(rem_cap);
                if take > 0 {
                    if top_item.is_empty() {
                        top_item = it.clone();
                    }
                    rem_cap -= take;
                    total_score += sc * (take as f64 / ship.capacity.max(1) as f64);
                    pack.push((it, take));
                }
            }

            if pack.is_empty() {
                // Consider empty repositioning only if destination has urgent cargo or ground goods to lift
                let has_dst_work = if dest == ctx.home_pid {
                    ctx.snap
                        .planets
                        .get(ctx.home_pid)
                        .is_some_and(|p| p.ground_storage_used > 0)
                } else if dest == ctx.home_sid {
                    ctx.needed_items.keys().any(|it| {
                        ctx.snap
                            .company
                            .station_stores
                            .get(ctx.home_sid)
                            .and_then(|m| m.get(it))
                            .copied()
                            .unwrap_or(0)
                            > 0
                    }) || (ship.location != ctx.home_pid
                        && ctx
                            .snap
                            .planets
                            .get(ctx.home_pid)
                            .is_some_and(|p| p.ground_storage_used > 0))
                } else {
                    false
                };
                if !has_dst_work {
                    continue;
                }
                total_score = 0.15;
            }

            let route_score = total_score / (ticks.max(1) as f64 * 0.15).max(1.0);
            if best_route
                .as_ref()
                .is_none_or(|(_, best_s, _, _)| route_score > *best_s)
            {
                let task = if pack.is_empty() {
                    ShipTask::Move {
                        to: dest.to_string(),
                    }
                } else if loc_is_st && dst_is_st {
                    ShipTask::Trade {
                        buy_station: ship.location.clone(),
                        sell_station: dest.to_string(),
                        item: top_item,
                    }
                } else {
                    ShipTask::Transport {
                        from: ship.location.clone(),
                        to: dest.to_string(),
                        item_hint: top_item,
                    }
                };
                best_route = Some((dest.as_str(), route_score, pack, task));
            }
        }

        if let Some((dest, _score, cargo, task)) = best_route {
            for (it, q) in &cargo {
                *loc_used_this_tick
                    .entry((ship.location.clone(), it.clone()))
                    .or_insert(0) += *q;
            }
            ship_tasks.insert(ship.id, task);
            intents.push(Intent::DispatchShip {
                ship_id: ship.id,
                from: ship.location.clone(),
                to: dest.to_string(),
                cargo,
            });
        } else {
            ship_tasks.insert(ship.id, ShipTask::Idle);
        }
    }
}
