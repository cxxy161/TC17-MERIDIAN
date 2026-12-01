use std::path::PathBuf;

use meridian_core::{
    bps_of, checked_notional, price_band_max, price_in_band, to_money, BankOpKind, Intent, Order,
    OrderId, OrderSide, ProductionCatalog, World, MONEY_SCALE, TRADE_FEE_BPS,
};

fn load_production_catalog() -> ProductionCatalog {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let json_path = manifest_dir
        .join("..")
        .join("..")
        .join("..")
        .join("data")
        .join("production.json");
    ProductionCatalog::load_from_file(&json_path)
        .unwrap_or_else(|e| panic!("Failed to load production.json at {json_path:?}: {e}"))
}

#[test]
fn test_production_json_loads_and_has_zero_deadlocks() {
    let catalog = load_production_catalog();
    assert_eq!(catalog.items.len(), 18);
    assert_eq!(catalog.buildings.len(), 8);
    assert_eq!(catalog.recipes.len(), 20);
    assert_eq!(catalog.professions.len(), 3);
    assert!(catalog.recipes_by_building.contains_key("recycling_plant"));
    assert!(catalog.items.contains_key("ship_medium"));
    assert!(catalog.items.contains_key("ship_large"));
    assert!(catalog.recipes.contains_key("build_ship_medium"));
    assert!(catalog.recipes.contains_key("build_ship_large"));
}

#[test]
fn test_conservation_across_banking_fees_and_npc_bankruptcies() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);

    // Spawn 1 player + 2 NPCs
    world
        .spawn_company("player1", "Player Corp", true, "mining_ind", "P1", 10_000.0)
        .expect("spawn player1");
    world
        .spawn_company("npc_rich", "Rich Agro", false, "agri_bio", "P2", 15_000.0)
        .expect("spawn npc_rich");
    world
        .spawn_company("npc_broke", "Broke Smelter", false, "mining_ind", "P1", 50.0)
        .expect("spawn npc_broke");

    // Put npc_broke deep in debt (within starter credit limit, then drain liquid cash below 50*CPI)
    {
        let borrow_amt = to_money(1_800.0);
        world.step_tick(vec![(
            "npc_broke".to_string(),
            vec![Intent::BankOp {
                planet_id: "P1".to_string(),
                op: BankOpKind::Borrow,
                amount: borrow_amt,
            }],
        )]);
    }

    world.companies.get_mut("player1").unwrap().add_ground_qty("P1", "water", 25);

    world.step_tick(vec![
        (
            "player1".to_string(),
            vec![
                Intent::BankOp {
                    planet_id: "P1".to_string(),
                    op: BankOpKind::Deposit,
                    amount: to_money(2_000.0),
                },
                Intent::DispatchShip {
                    ship_id: world.companies["player1"].ships[0].id,
                    from: "P1".to_string(),
                    to: "ST:P1".to_string(),
                    cargo: vec![("water".to_string(), 25)],
                },
            ],
        ),
        (
            "npc_rich".to_string(),
            vec![Intent::BankOp {
                planet_id: "P2".to_string(),
                op: BankOpKind::Deposit,
                amount: to_money(4_000.0),
            }],
        ),
    ]);

    assert_eq!(
        world.conservation_error(),
        0,
        "conservation error after initial deposit & dispatch"
    );

    // Wait for player1 ship to arrive at ST:P1 (P1 has 1.4g -> slightly more ticks)
    for _ in 0..10 {
        let rep = world.step_tick(vec![]);
        assert_eq!(world.conservation_error(), 0, "tick {}", rep.tick);
    }
    assert_eq!(world.companies["player1"].ships[0].location, "ST:P1");

    // Freeze npc_broke factories so it won't produce goods or pay wages before matching
    let npc_buildings: Vec<Intent> = world.companies["npc_broke"]
        .plots
        .iter()
        .flat_map(|pid| world.plots[pid].building_ids.iter().copied())
        .map(|bid| Intent::ToggleBuilding {
            building_id: bid,
            active: false,
        })
        .collect();
    world.step_tick(vec![("npc_broke".to_string(), npc_buildings)]);

    // Player1 posts sell order at ST:P1 priced right below npc_broke's remaining liquid cash;
    // npc_broke buys it -> liquid cash drops below 50*CPI while debt > est_assets * 3/4!
    let npc_cash = world.companies["npc_broke"].cash;
    let sell_qty = 25u32;
    let ask_price = ((npc_cash - to_money(5.0)) / (sell_qty as i64)).max(to_money(10.0));
    let p1_treasury_before = world.planets["P1"].treasury;
    let rep = world.step_tick(vec![
        (
            "player1".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:P1".to_string(),
                side: OrderSide::Sell,
                item_id: "power".to_string(),
                qty: sell_qty,
                price: ask_price,
            }],
        ),
        (
            "npc_broke".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:P1".to_string(),
                side: OrderSide::Buy,
                item_id: "power".to_string(),
                qty: sell_qty,
                price: ask_price,
            }],
        ),
    ]);
    assert_eq!(rep.rejected_intents, 0, "intents should not be rejected");
    assert_eq!(rep.fills.len(), 1, "expected 1 fill on ST:P1");
    let notional = ask_price * (sell_qty as i64);
    let expected_fee = (notional as i128 * TRADE_FEE_BPS as i128 / 10_000) as i64;
    assert_eq!(rep.fills[0].fee, expected_fee);
    assert_eq!(
        world.planets["P1"].treasury - p1_treasury_before,
        expected_fee,
        "0.5% trade station fee must credit planet treasury"
    );
    assert_eq!(world.conservation_error(), 0);

    // Run 300 ticks: player1 withdraws savings+interest mid-way; npc_broke should eventually go bankrupt
    let mut saw_npc_bankrupt = false;
    for t in 0..300 {
        let mut intents = vec![];
        if t == 150 {
            let withdraw_amt = world.companies["player1"].savings;
            if withdraw_amt > 0 {
                intents.push((
                    "player1".to_string(),
                    vec![Intent::BankOp {
                        planet_id: "P1".to_string(),
                        op: BankOpKind::Withdraw,
                        amount: withdraw_amt,
                    }],
                ));
            }
        }
        let report = world.step_tick(intents);
        assert_eq!(
            world.conservation_error(),
            0,
            "currency conservation broken at tick {}",
            report.tick
        );
        if report.bankruptcies.contains(&"npc_broke".to_string()) {
            saw_npc_bankrupt = true;
        }
        assert!(
            !report.bankruptcies.contains(&"player1".to_string()),
            "player1 must NEVER be force-bankrupted"
        );
    }

    assert!(
        saw_npc_bankrupt,
        "insolvent NPC should go bankrupt; remaining npc_broke={:?}",
        world.companies.get("npc_broke").map(|c| (c.cash, c.savings, c.debt, c.distress_ticks))
    );
    assert!(world.companies.contains_key("player1"));
    assert!(!world.companies.contains_key("npc_broke"));
}

#[test]
fn test_player_never_bankrupted_even_when_deeply_insolvent() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);

    world
        .spawn_company("player_poor", "Resilient Player", true, "mining_ind", "P1", 10.0)
        .expect("spawn player_poor");
    world
        .spawn_company("counterparty", "Counterparty", false, "agri_bio", "P2", 10_000.0)
        .expect("spawn counterparty");

    // Player borrows 2000 credits, then buys overpriced item from counterparty to have near-zero cash and high debt
    world.step_tick(vec![
        (
            "player_poor".to_string(),
            vec![Intent::BankOp {
                planet_id: "P1".to_string(),
                op: BankOpKind::Borrow,
                amount: to_money(2_000.0),
            }],
        ),
        (
            "counterparty".to_string(),
            vec![Intent::DispatchShip {
                ship_id: world.companies["counterparty"].ships[0].id,
                from: "P2".to_string(),
                to: "ST:P2".to_string(),
                cargo: vec![("water".to_string(), 5)],
            }],
        ),
    ]);

    for _ in 0..4 {
        world.step_tick(vec![]);
    }

    world.step_tick(vec![
        (
            "counterparty".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:P2".to_string(),
                side: OrderSide::Sell,
                item_id: "water".to_string(),
                qty: 1,
                price: to_money(2_000.0),
            }],
        ),
        (
            "player_poor".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:P2".to_string(),
                side: OrderSide::Buy,
                item_id: "water".to_string(),
                qty: 1,
                price: to_money(2_000.0),
            }],
        ),
    ]);

    // Step 200 ticks with player_poor holding tiny liquid cash and huge debt
    for _ in 0..200 {
        let rep = world.step_tick(vec![]);
        assert!(
            !rep.bankruptcies.contains(&"player_poor".to_string()),
            "player_poor was unexpectedly bankrupted at tick {}",
            rep.tick
        );
        assert_eq!(world.conservation_error(), 0);
    }
    assert!(world.companies.contains_key("player_poor"));
    assert!(world.companies["player_poor"].debt > to_money(2_000.0));
}

#[test]
fn test_orders_do_not_expire_after_48_ticks() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);

    world
        .spawn_company("maker", "Maker", true, "mining_ind", "P1", 5_000.0)
        .expect("spawn maker");

    world.step_tick(vec![(
        "maker".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Buy,
            item_id: "steel".to_string(),
            qty: 10,
            price: to_money(5.0),
        }],
    )]);

    let hub_bids_count = |w: &World| w.stations["ST:HUB"].bids.get("steel").map(|v| v.len()).unwrap_or(0);
    assert_eq!(hub_bids_count(&world), 1);

    // Advance 120 ticks (> 48T old expiry limit)
    for _ in 0..120 {
        world.step_tick(vec![]);
    }

    assert_eq!(
        hub_bids_count(&world),
        1,
        "orders must remain permanent until filled or cancelled (no 48T forced expiry)"
    );
    assert_eq!(world.conservation_error(), 0);
}

#[test]
fn test_manufacturing_recipe_switch_recycling_and_interplanetary_logistics() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);

    world
        .spawn_company("ind", "Ind Corp", true, "mining_ind", "P1", 20_000.0)
        .expect("spawn ind");

    // Inspect starter mine_smelter
    let plot_id = world.companies["ind"].plots[0];
    let smelter_id = world
        .plots[&plot_id]
        .building_ids
        .iter()
        .copied()
        .find(|bid| world.buildings[bid].building_type == "mine_smelter")
        .expect("mining_ind starter should include mine_smelter");

    // Seed inputs directly in company ground inventory on P1 for deterministic factory verification
    {
        let comp = world.companies.get_mut("ind").unwrap();
        comp.add_ground_qty("P1", "ore", 40);
        comp.add_ground_qty("P1", "power", 160);
        comp.add_ground_qty("P1", "waste", 20);
        comp.add_ground_qty("P1", "water", 40);
        comp.add_ground_qty("P1", "building_mat", 220);
        comp.add_ground_qty("P1", "steel", 110);
    }

    // Build a recycling_plant on the plot and switch mine_smelter to steel_electric
    let rep = world.step_tick(vec![(
        "ind".to_string(),
        vec![
            Intent::SetRecipe {
                building_id: smelter_id,
                recipe_id: "steel_electric".to_string(),
            },
            Intent::BuildFacility {
                plot_id,
                building_type: "recycling_plant".to_string(),
            },
        ],
    )]);
    assert_eq!(rep.rejected_intents, 0);
    assert_eq!(world.buildings[&smelter_id].recipe_id, "steel_electric");

    // Run 30 ticks (recycling_plant takes 8 build_ticks, then runs 3-tick recycle_waste cycles)
    for _ in 0..30 {
        world.step_tick(vec![]);
        assert_eq!(world.conservation_error(), 0);
    }

    let steel_produced = world.companies["ind"].ground_qty("P1", "steel");
    let cert_produced = world.companies["ind"].ground_qty("P1", "disposal_cert");
    assert!(steel_produced > 0, "steel_electric should produce steel");
    assert!(
        cert_produced > 0,
        "recycling_plant should process waste into disposal_cert"
    );

    // Multi-cargo ship dispatch: P1 -> ST:P1
    let ship_id = world.companies["ind"].ships[0].id;
    world.step_tick(vec![(
        "ind".to_string(),
        vec![Intent::DispatchShip {
            ship_id,
            from: "P1".to_string(),
            to: "ST:P1".to_string(),
            cargo: vec![
                ("steel".to_string(), steel_produced.min(5)),
                ("water".to_string(), 4),
            ],
        }],
    )]);

    for _ in 0..10 {
        world.step_tick(vec![]);
    }

    assert_eq!(world.companies["ind"].ships[0].location, "ST:P1");
    assert!(world.companies["ind"].station_qty("ST:P1", "steel") > 0);
    assert!(world.companies["ind"].station_qty("ST:P1", "water") > 0);

    // Verify snapshot_for produces complete script-ready data and direct same-system orbital route ST:P1 -> ST:P2
    let snap = world.snapshot_for("ind").expect("snapshot for ind");
    assert_eq!(snap.company.id, "ind");
    assert!(snap.quotes.contains_key("ST:P1"));
    assert!(snap.quotes.contains_key("ST:HUB"));
    let direct_p2 = snap.route_cost("ST:P1", "ST:P2");
    assert!(direct_p2.is_some(), "same-system direct ST:P1 -> ST:P2 route should exist");

    // Supply fuel at ST:P1 and dispatch directly ST:P1 -> ST:P2 with steel (no ST:HUB detour needed)
    let (_, req_fuel) = direct_p2.unwrap();
    world
        .companies
        .get_mut("ind")
        .unwrap()
        .add_station_qty("ST:P1", "fuel", req_fuel as i64);
    let rep_p2 = world.step_tick(vec![(
        "ind".to_string(),
        vec![Intent::DispatchShip {
            ship_id,
            from: "ST:P1".to_string(),
            to: "ST:P2".to_string(),
            cargo: vec![("steel".to_string(), 1)],
        }],
    )]);
    assert_eq!(rep_p2.rejected_intents, 0, "direct ST:P1 -> ST:P2 dispatch must succeed");
    for _ in 0..30 {
        world.step_tick(vec![]);
        if !world.companies["ind"].ships[0].is_busy(world.tick) {
            break;
        }
    }
    assert_eq!(world.companies["ind"].ships[0].location, "ST:P2");
    assert!(world.companies["ind"].station_qty("ST:P2", "steel") >= 1);
}

#[test]
fn test_npc_plot_90_percent_cap_reserves_land_for_players() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);

    // P2 has 135 developable plots -> 90% NPC cap = 121 plots
    let cap = world.npc_plot_cap_on("P2");
    assert_eq!(cap, 121);

    world
        .spawn_company("npc_landlord", "NPC Landlord", false, "env_recycle", "P2", 5_000_000.0)
        .expect("spawn npc");
    assert_eq!(world.npc_plot_count_on("P2"), 1);

    // Have the NPC buy explicit unclaimed slots until hitting the 90% ceiling
    for _ in 1..cap {
        let next_slot = world.planets["P2"].unclaimed_slot_ids()[0];
        let rep = world.step_tick(vec![(
            "npc_landlord".to_string(),
            vec![Intent::BuyPlot {
                planet_id: "P2".to_string(),
                slot_id: Some(next_slot),
                listing_id: None,
            }],
        )]);
        assert_eq!(rep.rejected_intents, 0);
    }
    assert_eq!(world.npc_plot_count_on("P2"), cap);

    // Next NPC BuyPlot AND spawning another NPC on P2 must BOTH be blocked!
    let extra_slot = world.planets["P2"].unclaimed_slot_ids()[0];
    let rep_over = world.step_tick(vec![(
        "npc_landlord".to_string(),
        vec![Intent::BuyPlot {
            planet_id: "P2".to_string(),
            slot_id: Some(extra_slot),
            listing_id: None,
        }],
    )]);
    assert_eq!(rep_over.rejected_intents, 1);
    assert!(world
        .spawn_company("npc_blocked", "Blocked", false, "agri_bio", "P2", 8_000.0)
        .is_err());

    // Meanwhile a human player can still claim the reserved 10% plots at an explicit slot!
    world
        .spawn_company("human_p2", "Human Pioneer", true, "agri_bio", "P2", 50_000.0)
        .expect("player must be able to spawn in the reserved 10% land");
    let chosen_slot = world.planets["P2"].unclaimed_slot_ids()[0];
    let rep_human = world.step_tick(vec![(
        "human_p2".to_string(),
        vec![Intent::BuyPlot {
            planet_id: "P2".to_string(),
            slot_id: Some(chosen_slot),
            listing_id: None,
        }],
    )]);
    assert_eq!(rep_human.rejected_intents, 0);
    // Double-buying the already-taken slot must fail cleanly (never silent random fallback)
    let rep_dup = world.step_tick(vec![(
        "human_p2".to_string(),
        vec![Intent::BuyPlot {
            planet_id: "P2".to_string(),
            slot_id: Some(chosen_slot),
            listing_id: None,
        }],
    )]);
    assert_eq!(rep_dup.rejected_intents, 1);
    assert_eq!(world.npc_plot_count_on("P2"), cap);
    assert_eq!(world.conservation_error(), 0);
}

#[test]
fn test_procedural_system_generation_2_to_5_planets_and_conservation() {
    let cat = load_production_catalog();
    let mut seen_counts = std::collections::HashSet::new();
    for seed in [
        11_u64, 42, 107, 2026, 7777, 98765, 133701, 404040, 555123, 888999, 10293847, 99112233,
    ] {
        let mut world = World::new_generated(cat.clone(), seed);
        assert_eq!(world.systems.len(), 1);
        assert!(world.systems.contains_key("S1"));
        assert!(world.stations.contains_key("ST:HUB"));
        let n_planets = world.planets.len();
        assert!(
            (2..=5).contains(&n_planets),
            "seed {seed} produced {n_planets} planets (expected 2..=5)"
        );
        seen_counts.insert(n_planets);

        let total_cities: u32 = world.planets.values().map(|p| p.city_count).sum();
        let total_pop: f64 = world.planets.values().map(|p| p.population).sum();
        for p in world.planets.values() {
            assert_eq!(p.system_id, "S1");
            assert!((0.05..=0.99).contains(&p.habitability));
            if p.habitability < 0.38 {
                assert_eq!(p.city_count, 0);
            } else {
                assert!((1..=10).contains(&p.city_count));
                assert!(p.population >= 300.0);
            }
        }
        if total_cities > 0 {
            assert!(
                (9_500.0..=10_500.0).contains(&total_pop),
                "seed {seed} initial urban pop={total_pop} out of ~10k range"
            );
        } else {
            assert_eq!(total_pop, 0.0);
        }

        // Verify zero currency drift across 12 ticks (including Hub storage rent & city demand ticks)
        let first_pid = world.planets.keys().min().unwrap().clone();
        world
            .spawn_company("probe_corp", "Probe", true, "mining_ind", &first_pid, 10_000.0)
            .expect("spawn probe corp");
        for _ in 0..12 {
            world.step_tick(vec![]);
            assert_eq!(
                world.conservation_error(),
                0,
                "seed {seed} leaked currency at tick {}",
                world.tick
            );
        }
    }
    assert!(
        seen_counts.len() >= 3,
        "expected diverse planet counts across seeds, got {seen_counts:?}"
    );
}

// ---------------------------------------------------------------------------
// Regression tests for the Critical cash-minting advisories (2026-11):
//   * CreateOrder escrow used a truncating `(qty * price) as Money` cast.
//   * match_all / DealOrder refunded more escrow than the buyer actually locked.
// ---------------------------------------------------------------------------

fn spawn_test_company(world: &mut World, id: &str, cash_credits: f64, home: &str) {
    world
        .spawn_company(id, id, false, "mining_ind", home, cash_credits)
        .unwrap_or_else(|e| panic!("spawn {id}: {e}"));
    // Freeze starter factories so per-tick wage payments don't perturb cash assertions.
    for b in world.buildings.values_mut() {
        if b.owner_id == id {
            b.active = false;
            b.active_batch = false;
        }
    }
}

#[test]
fn test_checked_money_helpers_reject_overflow_and_out_of_band_prices() {
    // Exactly the advisory payload: 3 * ((2^64+2)/3) = 2^64+2, which used to truncate to 2.
    let evil_price = (((1u128 << 64) + 2) / 3) as i64;
    assert!(checked_notional(3, evil_price).is_none());
    assert!(checked_notional(i64::MAX as u32, i64::MAX).is_none());
    assert!(checked_notional(0, 100).is_none());
    assert!(checked_notional(1, 0).is_none());
    assert!(checked_notional(1, -5).is_none());
    assert_eq!(checked_notional(3, 7), Some(21));

    // Price band: [1, ref*100] (ref is Money, so exactly 100x the reference price), with a
    // 1-credit floor when ref <= 0.
    assert!(!price_in_band(0, 10_000));
    assert!(price_in_band(1, 10_000));
    assert!(price_in_band(1_000, 10_000));
    assert!(!price_in_band(1i64 << 62, 10_000));
    assert_eq!(price_band_max(10_000), 10_000 * 100);
    assert_eq!(price_band_max(0), price_band_max(MONEY_SCALE));
    assert!(price_in_band(price_band_max(10_000), 10_000));
    assert!(!price_in_band(price_band_max(10_000) + 1, 10_000));
}

fn inject_order(world: &mut World, order: Order) {
    world
        .stations
        .get_mut(&order.station_id)
        .unwrap()
        .insert_order(order);
}

fn make_order(
    order_id: OrderId,
    owner: &str,
    side: OrderSide,
    item: &str,
    qty: u32,
    price: i64,
    escrow_cash: i64,
) -> Order {
    Order {
        order_id,
        owner_id: owner.to_string(),
        side,
        station_id: "ST:HUB".to_string(),
        item_id: item.to_string(),
        qty,
        total_qty: qty,
        price,
        escrow_cash,
        created_tick: 0,
    }
}

#[test]
fn test_create_order_rejects_truncating_qty_times_price() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    spawn_test_company(&mut world, "buyer", 1_000_000.0, "P1");

    // qty=3, price=(2^64+2)/3: the old `(qty * price) as Money` cast wrapped 2^64+2 down to 2.
    let evil_price = (((1u128 << 64) + 2) / 3) as i64;
    assert!(evil_price > 0);
    assert!(
        (evil_price as i128) * 3 > i64::MAX as i128,
        "fixture must overflow i64 when multiplied by 3"
    );

    let cash_before = world.companies["buyer"].cash;
    let rep = world.step_tick(vec![(
        "buyer".to_string(),
        vec![
            Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Buy,
                item_id: "steel".to_string(),
                qty: 3,
                price: evil_price,
            },
            // Sell orders lock no cash, but a sky-high ask must be rejected too (price band).
            Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Sell,
                item_id: "steel".to_string(),
                qty: 3,
                price: evil_price,
            },
        ],
    )]);
    assert_eq!(
        rep.rejected_intents, 2,
        "both truncating/out-of-band orders must be rejected"
    );
    assert_eq!(
        world.companies["buyer"].cash, cash_before,
        "a rejected order must never take or mint escrow"
    );
    let hub = &world.stations["ST:HUB"];
    assert!(hub.bids.get("steel").map(|v| v.is_empty()).unwrap_or(true));
    assert!(hub.asks.get("steel").map(|v| v.is_empty()).unwrap_or(true));
    assert_eq!(world.conservation_error(), 0);

    // Sanity check: a normal (bounded) order is still accepted.
    let rep = world.step_tick(vec![(
        "buyer".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Buy,
            item_id: "steel".to_string(),
            qty: 2,
            price: to_money(5.0),
        }],
    )]);
    assert_eq!(rep.rejected_intents, 0);
    assert_eq!(world.companies["buyer"].cash, cash_before - 2 * to_money(5.0));
    assert_eq!(world.conservation_error(), 0);
}

#[test]
fn test_deal_order_with_absurd_price_cannot_credit_either_side() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    spawn_test_company(&mut world, "buyer", 10_000.0, "P1");
    spawn_test_company(&mut world, "seller", 0.0, "P1");

    let absurd = 1i64 << 62;

    // A resting ASK at 2^62: the caller must not wrap cash into a negative balance.
    let ask_id = 900_001;
    inject_order(
        &mut world,
        make_order(ask_id, "seller", OrderSide::Sell, "steel", 10, absurd, 0),
    );
    let buyer_before = world.companies["buyer"].cash;
    let rep = world.step_tick(vec![(
        "buyer".to_string(),
        vec![Intent::DealOrder {
            order_id: ask_id,
            amount: 1,
        }],
    )]);
    assert_eq!(rep.rejected_intents, 1, "out-of-band ask must be rejected");
    assert!(rep.fills.is_empty(), "no fill may be produced from a 2^62 ask");
    assert_eq!(
        world.companies["buyer"].cash, buyer_before,
        "buyer must not be debited (or credited) on an absurd ask"
    );
    assert_eq!(world.companies["seller"].cash, 0, "seller must not go negative");
    assert!(
        world.stations["ST:HUB"].asks["steel"]
            .iter()
            .any(|o| o.order_id == ask_id),
        "rejected resting order must stay in the book"
    );

    // A resting BID at 2^62 with zero escrow: the caller sells goods into it and must not be paid.
    world
        .companies
        .get_mut("buyer")
        .unwrap()
        .add_station_qty("ST:HUB", "power", 5);
    let bid_id = 900_002;
    inject_order(
        &mut world,
        make_order(bid_id, "seller", OrderSide::Buy, "power", 5, absurd, 0),
    );
    let cash_before = world.companies["buyer"].cash;
    let rep = world.step_tick(vec![(
        "buyer".to_string(),
        vec![Intent::DealOrder {
            order_id: bid_id,
            amount: 2,
        }],
    )]);
    assert_eq!(rep.rejected_intents, 1);
    assert_eq!(
        world.companies["buyer"].cash, cash_before,
        "seller of goods must not receive minted cash"
    );
    assert_eq!(world.companies["buyer"].station_qty("ST:HUB", "power"), 5);
    assert!(
        world.stations["ST:HUB"].bids["power"]
            .iter()
            .any(|o| o.order_id == bid_id)
    );

    // A resting bid at a sane price but under-escrowed: reject instead of creating negative escrow.
    let bid_id2 = 900_003;
    inject_order(
        &mut world,
        make_order(bid_id2, "seller", OrderSide::Buy, "power", 5, 1_000, 10),
    );
    let rep = world.step_tick(vec![(
        "buyer".to_string(),
        vec![Intent::DealOrder {
            order_id: bid_id2,
            amount: 1,
        }],
    )]);
    assert_eq!(rep.rejected_intents, 1, "under-escrowed bid must be rejected");
    let bid = world.stations["ST:HUB"].bids["power"]
        .iter()
        .find(|o| o.order_id == bid_id2)
        .expect("under-escrowed bid must be re-inserted untouched");
    assert_eq!(bid.qty, 5);
    assert_eq!(bid.escrow_cash, 10);
    assert_eq!(world.companies["buyer"].cash, cash_before);
    assert_eq!(world.companies["buyer"].station_qty("ST:HUB", "power"), 5);
}

#[test]
fn test_partial_fill_refund_bounded_by_escrow_and_cash_conserved() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    spawn_test_company(&mut world, "buyer", 100_000.0, "P1");
    spawn_test_company(&mut world, "seller", 0.0, "P1");
    world
        .companies
        .get_mut("seller")
        .unwrap()
        .add_station_qty("ST:HUB", "steel", 1);

    // Seller rests a cheaper ask first, so the later crossing bid gets price improvement.
    let rep = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Sell,
            item_id: "steel".to_string(),
            qty: 1,
            price: 900,
        }],
    )]);
    assert_eq!(rep.rejected_intents, 0);
    assert!(rep.fills.is_empty());

    let buyer_cash_before = world.companies["buyer"].cash;
    let seller_cash_before = world.companies["seller"].cash;

    // 3 units bid at 1000 vs 1 unit ask at 900 -> partial fill with a refund of 100.
    let rep = world.step_tick(vec![(
        "buyer".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Buy,
            item_id: "steel".to_string(),
            qty: 3,
            price: 1_000,
        }],
    )]);
    assert_eq!(rep.rejected_intents, 0);
    let fill = rep
        .fills
        .iter()
        .find(|f| f.item_id == "steel")
        .expect("expected a steel fill");
    assert_eq!(fill.qty, 1);
    assert_eq!(fill.price, 900);
    assert_eq!(fill.notional, 900);
    assert_eq!(fill.fee, bps_of(900, TRADE_FEE_BPS));
    assert_eq!(fill.fee, 4);
    assert_eq!(fill.seller_proceeds, 896);
    // Escrow for take was 1 * 1000 = 1000; the buyer overpaid 100 and must get exactly that back.
    assert_eq!(fill.buyer_refund, 100);
    let escrow_for_take = 1_000;
    assert!(
        fill.buyer_refund <= escrow_for_take,
        "refund {} exceeded escrowed {}",
        fill.buyer_refund,
        escrow_for_take
    );
    assert_eq!(
        fill.buyer_refund + fill.seller_proceeds + fill.fee,
        escrow_for_take,
        "released escrow must equal refund + seller proceeds + fee"
    );
    assert_eq!(fill.seller_proceeds + fill.fee, fill.notional);

    let (bid_qty, bid_escrow) = {
        let bid = world.stations["ST:HUB"].bids["steel"]
            .iter()
            .find(|o| o.owner_id == "buyer")
            .expect("remaining bid");
        (bid.qty, bid.escrow_cash)
    };
    assert_eq!(bid_qty, 2, "1 of 3 units filled");
    assert_eq!(bid_escrow, 2_000, "remaining escrow must match remaining qty");
    assert!(bid_escrow >= 0);

    // buyer + seller + fee credits + escrow must be unchanged by the fill.
    let total_after = world.companies["buyer"].cash
        + world.companies["seller"].cash
        + fill.fee
        + bid_escrow;
    assert_eq!(
        total_after,
        buyer_cash_before + seller_cash_before,
        "buyer+seller+fee+escrow delta must net to zero"
    );
    assert_eq!(world.conservation_error(), 0);

    // A corrupt/legacy bid whose escrow cannot cover even one unit must be evicted, not refunded.
    spawn_test_company(&mut world, "victim", 10_000.0, "P1");
    let victim_cash = world.companies["victim"].cash;
    let corrupt_id = 900_010;
    inject_order(
        &mut world,
        make_order(corrupt_id, "victim", OrderSide::Buy, "power", 10, 1_000, 2),
    );
    inject_order(
        &mut world,
        make_order(900_011, "seller", OrderSide::Sell, "power", 1, 1_000, 0),
    );
    let rep = world.step_tick(vec![]);
    assert!(
        rep.fills.iter().all(|f| f.item_id != "power"),
        "an under-escrowed bid must never produce a fill"
    );
    assert_eq!(
        world.companies["victim"].cash, victim_cash,
        "evicting a corrupt bid must not refund phantom escrow"
    );
    assert!(
        world.stations["ST:HUB"]
            .bids
            .get("power")
            .map(|v| v.iter().all(|o| o.order_id != corrupt_id))
            .unwrap_or(true),
        "under-escrowed bid must be removed from the book"
    );
    assert_eq!(world.conservation_error(), 0);
}

struct TestRng(u64);

impl TestRng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }
}

#[test]
fn test_random_qty_price_take_invariants() {
    let catalog = load_production_catalog();
    for seed in 0..24u64 {
        let mut world = World::new_standard(catalog.clone());
        spawn_test_company(&mut world, "mm", 1_000_000.0, "P1");
        spawn_test_company(&mut world, "npc", 1_000_000.0, "P2");
        for cid in ["mm", "npc"] {
            world
                .companies
                .get_mut(cid)
                .unwrap()
                .add_station_qty("ST:HUB", "steel", 10_000);
        }

        let mut rng = TestRng(seed.wrapping_add(0xA5A5_5A5A_1234_5678));
        for round in 0..12 {
            let qty = (rng.next() % 20) as u32 + 1;
            let price = (rng.next() % 5_000) as i64 + 1;
            let npc_price = match rng.next() % 3 {
                0 => price,
                1 => price.saturating_mul(2),
                _ => (price / 2).max(1),
            };
            let take = (rng.next() % 25) as u32 + 1;
            let (mm_side, npc_side) = if rng.next() % 2 == 0 {
                (OrderSide::Buy, OrderSide::Sell)
            } else {
                (OrderSide::Sell, OrderSide::Buy)
            };

            let mut batches: Vec<(String, Vec<Intent>)> = vec![
                (
                    "mm".to_string(),
                    vec![Intent::CreateOrder {
                        station_id: "ST:HUB".to_string(),
                        side: mm_side,
                        item_id: "steel".to_string(),
                        qty,
                        price,
                    }],
                ),
                (
                    "npc".to_string(),
                    vec![Intent::CreateOrder {
                        station_id: "ST:HUB".to_string(),
                        side: npc_side,
                        item_id: "steel".to_string(),
                        qty: (rng.next() % 20) as u32 + 1,
                        price: npc_price,
                    }],
                ),
            ];

            // Random DealOrder against a random live order on the Hub book.
            let hub = &world.stations["ST:HUB"];
            let live: Vec<OrderId> = hub
                .bids
                .values()
                .chain(hub.asks.values())
                .flat_map(|v| v.iter())
                .map(|o| o.order_id)
                .collect();
            if !live.is_empty() {
                let oid = live[(rng.next() as usize) % live.len()];
                let actor = if rng.next() % 2 == 0 { "mm" } else { "npc" };
                batches.push((
                    actor.to_string(),
                    vec![Intent::DealOrder {
                        order_id: oid,
                        amount: take,
                    }],
                ));
            }

            let rep = world.step_tick(batches);
            assert_eq!(
                world.conservation_error(),
                0,
                "seed {seed} round {round}: currency conservation broken"
            );

            // Every resting bid must still be exactly covered by its escrow.
            for st in world.stations.values() {
                for orders in st.bids.values() {
                    for o in orders {
                        assert!(
                            o.escrow_cash >= 0,
                            "seed {seed} round {round}: negative escrow on order {}",
                            o.order_id
                        );
                        let nominal = checked_notional(o.qty, o.price).unwrap_or_else(|| {
                            panic!(
                                "seed {seed} round {round}: bid {} has invalid qty*price ({}, {})",
                                o.order_id, o.qty, o.price
                            )
                        });
                        assert_eq!(
                            o.escrow_cash, nominal,
                            "seed {seed} round {round}: escrow mismatch on order {}",
                            o.order_id
                        );
                    }
                }
                for orders in st.asks.values() {
                    for o in orders {
                        assert!(o.escrow_cash >= 0);
                        assert!(o.qty > 0);
                        assert!(o.price > 0);
                    }
                }
            }

            for c in world.companies.values() {
                assert!(
                    c.cash >= 0 && c.savings >= 0 && c.debt >= 0,
                    "seed {seed} round {round}: negative balance on {}",
                    c.id
                );
            }

            for fill in &rep.fills {
                assert!(fill.qty > 0);
                assert!(fill.price > 0);
                assert!(fill.notional > 0);
                assert!(fill.fee >= 0);
                assert!(fill.seller_proceeds >= 0);
                assert!(fill.buyer_refund >= 0);
                assert_eq!(fill.notional, fill.qty as i64 * fill.price);
                assert_eq!(fill.seller_proceeds, fill.qty as i64 * fill.price - fill.fee);
            }
        }
    }
}

#[test]
fn test_bank_credit_limit_reserve_guard_and_overdue_25pct_garnishment() {
    use meridian_core::{LOAN_TERM_TICKS, OVERDUE_GARNISH_BPS};

    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);

    world
        .spawn_company("depositor", "Depositor", true, "mining_ind", "P1", 40_000.0)
        .unwrap();
    world
        .spawn_company("borrower", "Borrower", true, "mining_ind", "P1", 100.0)
        .unwrap();
    world
        .spawn_company("buyer", "Buyer", true, "mining_ind", "P1", 20_000.0)
        .unwrap();

    // Depositor puts 30,000 into P1 bank; borrower tries to borrow 19,629 (must fail credit limit).
    let rep1 = world.step_tick(vec![
        (
            "depositor".to_string(),
            vec![Intent::BankOp {
                planet_id: "P1".to_string(),
                op: BankOpKind::Deposit,
                amount: to_money(30_000.0),
            }],
        ),
        (
            "borrower".to_string(),
            vec![Intent::BankOp {
                planet_id: "P1".to_string(),
                op: BankOpKind::Borrow,
                amount: to_money(19_629.0),
            }],
        ),
    ]);
    assert_eq!(rep1.rejected_intents, 1, "19,629 borrow on 100 equity must be rejected");
    assert_eq!(world.companies["borrower"].debt, 0);

    // Borrower CAN borrow within starter credit limit (~2,000 * cpi), and depositor can still withdraw reserves.
    let borrow_amt = to_money(1_500.0);
    let rep2 = world.step_tick(vec![(
        "borrower".to_string(),
        vec![Intent::BankOp {
            planet_id: "P1".to_string(),
            op: BankOpKind::Borrow,
            amount: borrow_amt,
        }],
    )]);
    assert_eq!(rep2.rejected_intents, 0);
    assert!(world.companies["borrower"].debt >= borrow_amt);
    let due_tick = world.companies["borrower"].debt_due_tick.unwrap();
    assert_eq!(due_tick, world.tick + LOAN_TERM_TICKS);

    // Depositor must still be able to withdraw >= 25% reserve floor (7,500 credits).
    let rep_wd = world.step_tick(vec![(
        "depositor".to_string(),
        vec![Intent::BankOp {
            planet_id: "P1".to_string(),
            op: BankOpKind::Withdraw,
            amount: to_money(7_500.0),
        }],
    )]);
    assert_eq!(rep_wd.rejected_intents, 0, "depositor reserve must stay withdrawable");

    // Advance past due_tick so borrower becomes overdue.
    while world.tick <= due_tick {
        world.step_tick(vec![]);
    }
    assert!(world.companies["borrower"].is_debt_overdue(world.tick));

    // Overdue borrower cannot borrow more or buy new plots while in default.
    let free_slot = world.planets["P1"]
        .surface_tiles
        .iter()
        .find(|t| !t.is_city && t.owner_id.is_none())
        .unwrap()
        .slot_id;
    let rep_blocked = world.step_tick(vec![(
        "borrower".to_string(),
        vec![
            Intent::BankOp {
                planet_id: "P1".to_string(),
                op: BankOpKind::Borrow,
                amount: to_money(100.0),
            },
            Intent::BuyPlot {
                planet_id: "P1".to_string(),
                slot_id: Some(free_slot),
                listing_id: None,
            },
        ],
    )]);
    assert_eq!(rep_blocked.rejected_intents, 2);

    // Give borrower steel at ST:HUB to sell while overdue -> 25% of proceeds automatically garnish debt!
    world
        .companies
        .get_mut("borrower")
        .unwrap()
        .add_station_qty("ST:HUB", "steel", 100);
    let debt_before = world.companies["borrower"].debt;
    let cash_before = world.companies["borrower"].cash;
    let reserves_before = world.planets["P1"].bank.reserves;

    let sell_price = to_money(2.0);
    let rep_sell = world.step_tick(vec![
        (
            "borrower".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Sell,
                item_id: "steel".to_string(),
                qty: 100,
                price: sell_price,
            }],
        ),
        (
            "buyer".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Buy,
                item_id: "steel".to_string(),
                qty: 100,
                price: sell_price,
            }],
        ),
    ]);
    assert_eq!(rep_sell.fills.len(), 1);

    let debt_after = world.companies["borrower"].debt;
    let cash_after = world.companies["borrower"].cash;
    let reserves_after = world.planets["P1"].bank.reserves;
    let garnished = debt_before - debt_after;
    let gross_notional = to_money(200.0);
    let fee = bps_of(gross_notional, meridian_core::TRADE_FEE_BPS);
    let proceeds = gross_notional - fee;
    // Garnishment is 25% of proceeds, credited in full to bank reserves; the borrower's debt also
    // accrues one tick of interest in the same step, so the *observed* debt reduction is
    // (garnish - interest) while the reserve/cash deltas are exact.
    let expected_garnish = bps_of(proceeds, OVERDUE_GARNISH_BPS);
    assert_eq!(reserves_after - reserves_before, expected_garnish);
    assert_eq!(cash_after - cash_before, proceeds - expected_garnish);
    assert!(
        garnished <= expected_garnish && garnished + 2_000 >= expected_garnish,
        "expected ~{expected_garnish} garnished (minus 1 tick interest), got {garnished}"
    );
    assert_eq!(world.conservation_error(), 0);
}

#[test]
fn test_deal_order_enforces_price_priority_and_ema_ramps_smoothly() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);

    spawn_test_company(&mut world, "cheap_seller", 5_000.0, "P1");
    spawn_test_company(&mut world, "high_seller", 5_000.0, "P1");
    spawn_test_company(&mut world, "attacker", 50_000.0, "P1");

    world
        .companies
        .get_mut("cheap_seller")
        .unwrap()
        .add_station_qty("ST:HUB", "steel", 10);
    world
        .companies
        .get_mut("high_seller")
        .unwrap()
        .add_station_qty("ST:HUB", "steel", 10);

    // Seed normal baseline trade at 4.0 so EMA has history.
    world
        .companies
        .get_mut("attacker")
        .unwrap()
        .add_station_qty("ST:HUB", "steel", 5);
    world.step_tick(vec![
        (
            "cheap_seller".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Sell,
                item_id: "steel".to_string(),
                qty: 5,
                price: to_money(4.0),
            }],
        ),
        (
            "attacker".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Buy,
                item_id: "steel".to_string(),
                qty: 5,
                price: to_money(4.0),
            }],
        ),
    ]);
    let ema_before = world.stations["ST:HUB"].ema_slow["steel"];

    // Post cheap ask (4.0) and overpriced ask (100.0).
    world.step_tick(vec![
        (
            "cheap_seller".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Sell,
                item_id: "steel".to_string(),
                qty: 5,
                price: to_money(4.0),
            }],
        ),
        (
            "high_seller".to_string(),
            vec![Intent::CreateOrder {
                station_id: "ST:HUB".to_string(),
                side: OrderSide::Sell,
                item_id: "steel".to_string(),
                qty: 5,
                price: to_money(100.0),
            }],
        ),
    ]);

    let high_oid = world.stations["ST:HUB"].asks["steel"]
        .iter()
        .find(|o| o.owner_id == "high_seller")
        .unwrap()
        .order_id;

    // DealOrder skipping the cheaper 4.0 ask to hit 100.0 ask must be rejected!
    let rep_skip = world.step_tick(vec![(
        "attacker".to_string(),
        vec![Intent::DealOrder {
            order_id: high_oid,
            amount: 1,
        }],
    )]);
    assert_eq!(rep_skip.rejected_intents, 1, "DealOrder must not skip better-priced ask");
    assert_eq!(world.stations["ST:HUB"].ema_slow["steel"], ema_before);
}

#[test]
fn test_out_of_band_evicted_valid_bid_refunds_escrow_and_conserves_currency() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    spawn_test_company(&mut world, "buyer", 500_000.0, "P1");
    spawn_test_company(&mut world, "seller", 0.0, "P1");
    world
        .companies
        .get_mut("seller")
        .unwrap()
        .add_station_qty("ST:HUB", "oxygen", 10);

    // Simulate a market where oxygen previously traded at a high price (100 credits)
    // so a high bid at 4,000 credits is valid inside the 100x band when placed.
    world
        .stations
        .get_mut("ST:HUB")
        .unwrap()
        .last_trade_price
        .insert("oxygen".to_string(), to_money(100.0));

    let bid_price = to_money(4_000.0);
    let rep = world.step_tick(vec![(
        "buyer".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Buy,
            item_id: "oxygen".to_string(),
            qty: 5,
            price: bid_price,
        }],
    )]);
    assert_eq!(rep.rejected_intents, 0);
    assert_eq!(world.conservation_error(), 0);
    let cash_after_bid = world.companies["buyer"].cash;

    // Later, oxygen reference price collapses to 10 credits so band_max = 1,000 credits.
    // When a crossing ask arrives, the stale 4,000-credit bid is out of band and evicted;
    // its 20,000 credits of locked escrow must be refunded to buyer with zero conservation drift.
    world
        .stations
        .get_mut("ST:HUB")
        .unwrap()
        .last_trade_price
        .insert("oxygen".to_string(), to_money(10.0));

    let rep2 = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Sell,
            item_id: "oxygen".to_string(),
            qty: 1,
            price: to_money(10.0),
        }],
    )]);
    assert_eq!(rep2.rejected_intents, 0);
    assert_eq!(
        world.companies["buyer"].cash,
        cash_after_bid + 5 * bid_price,
        "valid out-of-band bid must refund its locked escrow cleanly on eviction"
    );
    assert_eq!(
        world.conservation_error(),
        0,
        "evicting a validly escrowed out-of-band order must preserve currency conservation"
    );
    assert!(
        !world.stations["ST:HUB"]
            .bids
            .get("oxygen")
            .is_some_and(|v| v.iter().any(|o| o.price == bid_price)),
        "out-of-band bid must be removed from top of book so it does not wedge matching"
    );
}

#[test]
fn test_deal_order_can_fill_resting_planet_buy_order() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    world
        .spawn_company("player1", "Player Corp", true, "env_recycle", "P2", 10_000.0)
        .expect("spawn player1");
    world
        .companies
        .get_mut("player1")
        .unwrap()
        .add_station_qty("ST:P2", "water", 100);

    // Tick 1: planet places its resting PLANET:P2 buy order at end of 1c
    let rep1 = world.step_tick(vec![]);
    assert_eq!(rep1.rejected_intents, 0);

    let planet_bid = world.stations["ST:P2"]
        .bids
        .get("water")
        .and_then(|v| v.iter().find(|o| o.owner_id == "PLANET:P2"))
        .cloned()
        .expect("PLANET:P2 water bid should exist after tick 1");

    let cash_before = world.companies["player1"].cash;
    let take_qty = planet_bid.qty.min(5).max(1);
    let rep2 = world.step_tick(vec![(
        "player1".to_string(),
        vec![Intent::DealOrder {
            order_id: planet_bid.order_id,
            amount: take_qty,
        }],
    )]);
    assert_eq!(
        rep2.rejected_intents, 0,
        "DealOrder targeting a visible PLANET:* bid from previous tick must not fail with -5"
    );
    assert!(
        world.companies["player1"].cash > cash_before,
        "player1 must receive sale proceeds from filling PLANET:P2 bid"
    );
    assert!(
        world.planets["P2"].bought_this_tick.get("water").copied().unwrap_or(0) >= take_qty,
        "PLANET:P2 bought_this_tick must count DealOrder fills"
    );
    assert_eq!(world.conservation_error(), 0);
}

#[test]
fn test_instant_power_refunds_to_ground_blocks_shipping_and_migrates() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    spawn_test_company(&mut world, "p_pwr", 5_000.0, "P1");
    world.companies.get_mut("p_pwr").unwrap().add_ground_qty("P1", "power", 50);

    // Selling power at ST:P1 deducts from ground_inv, and CancelOrder must return it to ground_inv (never ST:P1).
    let rep1 = world.step_tick(vec![(
        "p_pwr".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:P1".to_string(),
            side: OrderSide::Sell,
            item_id: "power".to_string(),
            qty: 20,
            price: to_money(2.0),
        }],
    )]);
    assert_eq!(rep1.rejected_intents, 0);
    assert_eq!(world.companies["p_pwr"].ground_qty("P1", "power"), 90);
    let oid = world.stations["ST:P1"].asks["power"]
        .iter()
        .find(|o| o.owner_id == "p_pwr")
        .expect("resting power ask")
        .order_id;

    let rep2 = world.step_tick(vec![(
        "p_pwr".to_string(),
        vec![Intent::CancelOrder { order_id: oid }],
    )]);
    assert_eq!(rep2.rejected_intents, 0);
    assert_eq!(world.companies["p_pwr"].station_qty("ST:P1", "power"), 0);
    assert!(world.companies["p_pwr"].ground_qty("P1", "power") >= 108);

    // Shipping instant items (power) must be rejected.
    let ship_id = world.companies["p_pwr"].ships[0].id;
    let rep3 = world.step_tick(vec![(
        "p_pwr".to_string(),
        vec![Intent::DispatchShip {
            ship_id,
            from: "P1".to_string(),
            to: "ST:P1".to_string(),
            cargo: vec![("power".to_string(), 5)],
        }],
    )]);
    assert_eq!(rep3.rejected_intents, 1);

    // Trading instant items at ST:HUB must be rejected.
    let rep4 = world.step_tick(vec![(
        "p_pwr".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Buy,
            item_id: "power".to_string(),
            qty: 5,
            price: to_money(2.0),
        }],
    )]);
    assert_eq!(rep4.rejected_intents, 1);

    // Legacy trapped station_inv instant items migrate cleanly back to ground_inv.
    world.companies.get_mut("p_pwr").unwrap().add_station_qty("ST:P1", "power", 123);
    let moved = world.migrate_instant_station_inventory();
    assert_eq!(moved, 123);
    assert_eq!(world.companies["p_pwr"].station_qty("ST:P1", "power"), 0);
    assert!(world.companies["p_pwr"].ground_qty("P1", "power") >= 230);
}

#[test]
fn test_deploy_and_pack_ship_roundtrip_enforces_durability() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    spawn_test_company(&mut world, "p_ship", 5_000.0, "P1");
    let init_ships = world.companies["p_ship"].ships.len();
    world.companies.get_mut("p_ship").unwrap().add_ground_qty("P1", "ship_medium", 1);

    let rep1 = world.step_tick(vec![(
        "p_ship".to_string(),
        vec![Intent::DeployShip {
            location: "P1".to_string(),
            ship_type: "ship_medium".to_string(),
            qty: 1,
        }],
    )]);
    assert_eq!(rep1.rejected_intents, 0);
    assert_eq!(world.companies["p_ship"].ground_qty("P1", "ship_medium"), 0);
    assert_eq!(world.companies["p_ship"].ships.len(), init_ships + 1);
    let new_ship_id = world.companies["p_ship"].ships.last().unwrap().id;

    // Damaged ship cannot be packed back into inventory.
    world.companies.get_mut("p_ship").unwrap().ships.last_mut().unwrap().durability = 75.0;
    let rep2 = world.step_tick(vec![(
        "p_ship".to_string(),
        vec![Intent::PackShip { ship_id: new_ship_id }],
    )]);
    assert_eq!(rep2.rejected_intents, 1);

    // Restored to full durability, PackShip returns ship_medium to ground_inv cleanly.
    world.companies.get_mut("p_ship").unwrap().ships.last_mut().unwrap().durability = 100.0;
    let rep3 = world.step_tick(vec![(
        "p_ship".to_string(),
        vec![Intent::PackShip { ship_id: new_ship_id }],
    )]);
    assert_eq!(rep3.rejected_intents, 0);
    assert_eq!(world.companies["p_ship"].ships.len(), init_ships);
    assert_eq!(world.companies["p_ship"].ground_qty("P1", "ship_medium"), 1);
}

#[test]
fn test_planet_bid_order_id_persists_and_city_stock_resists_pump() {
    let catalog = load_production_catalog();
    let mut world = World::new_standard(catalog);
    spawn_test_company(&mut world, "p_mm", 50_000.0, "P1");
    world.companies.get_mut("p_mm").unwrap().add_station_qty("ST:P1", "water", 100);

    // Seed city_stock and check order_id stability across ticks on P2 (habitable city)
    world.planets.get_mut("P2").unwrap().city_stock.insert("water".to_string(), 20);
    world.step_tick(vec![]);
    let oid1 = world.stations["ST:P2"]
        .bids
        .get("water")
        .and_then(|v| v.iter().find(|o| o.owner_id == "PLANET:P2"))
        .map(|o| o.order_id);
    world.step_tick(vec![]);
    let oid2 = world.stations["ST:P2"]
        .bids
        .get("water")
        .and_then(|v| v.iter().find(|o| o.owner_id == "PLANET:P2"))
        .map(|o| o.order_id);
    assert!(oid1.is_some(), "PLANET:P2 water bid must exist");
    assert_eq!(oid1, oid2, "resting PLANET:* order_id must persist across ticks");

    // Post a pumped 10x ask: city must draw from city_stock instead of paying 10x!
    world.companies.get_mut("p_mm").unwrap().add_station_qty("ST:P2", "water", 100);
    let stock_before = world.planets["P2"].city_stock.get("water").copied().unwrap_or(0);
    let rep = world.step_tick(vec![(
        "p_mm".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:P2".to_string(),
            side: OrderSide::Sell,
            item_id: "water".to_string(),
            qty: 10,
            price: to_money(25.0),
        }],
    )]);
    assert_eq!(rep.rejected_intents, 0);
    assert!(
        rep.fills.iter().all(|f| !(f.buyer_id == "PLANET:P2" && f.item_id == "water" && f.price >= to_money(25.0))),
        "city with stockpile must not chase pumped 10x asks"
    );
    let stock_after = world.planets["P2"].city_stock.get("water").copied().unwrap_or(0);
    assert!(
        stock_after < stock_before,
        "city_stock should be consumed during spike (before={stock_before}, after={stock_after})"
    );
}

#[test]
fn test_ship_fuel_tank_storage_limits_warehouse_and_list_land() {
    let mut world = World::new_standard(load_production_catalog());
    world
        .spawn_company("seller".to_string(), "Seller".to_string(), true, "mining_ind", "P1", 50_000.0)
        .unwrap();
    world
        .spawn_company("buyer".to_string(), "Buyer".to_string(), true, "env_recycle", "P2", 50_000.0)
        .unwrap();

    // Starter plot on P1 gives 10,000 ground storage; ST:HUB gives 5,000; ST:P1 gives 10,000.
    assert_eq!(world.ground_storage_capacity("seller", "P1"), 10_000);
    assert_eq!(world.station_storage_capacity("ST:HUB"), 5_000);
    assert_eq!(world.station_storage_capacity("ST:P1"), 10_000);

    // Hub storage limit blocks buy order exceeding 5,000
    let rep_full = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::CreateOrder {
            station_id: "ST:HUB".to_string(),
            side: OrderSide::Buy,
            item_id: "ore".to_string(),
            qty: 5_001,
            price: to_money(2.0),
        }],
    )]);
    assert_eq!(rep_full.rejected_intents, 1);

    // RefuelShip tops up ship fuel tank from location inventory
    let ship_id = world.companies["seller"].ships[0].id;
    world.companies.get_mut("seller").unwrap().ships[0].fuel = 2;
    world.companies.get_mut("seller").unwrap().add_ground_qty("P1", "fuel", 10);
    let rep_refuel = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::RefuelShip { ship_id, amount: Some(5) }],
    )]);
    assert_eq!(rep_refuel.rejected_intents, 0);
    assert_eq!(world.companies["seller"].ships[0].fuel, 7);

    // Refuel with amount: None fills to fuel_capacity (20 for small)
    world.companies.get_mut("seller").unwrap().add_ground_qty("P1", "fuel", 30);
    let rep_full_refuel = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::RefuelShip { ship_id, amount: None }],
    )]);
    assert_eq!(rep_full_refuel.rejected_intents, 0);
    assert_eq!(world.companies["seller"].ships[0].fuel, 20);

    // Building a warehouse adds +20,000 ground capacity
    let plot_id = world.companies["seller"].plots[0];
    world.companies.get_mut("seller").unwrap().add_ground_qty("P1", "building_mat", 200);
    world.companies.get_mut("seller").unwrap().add_ground_qty("P1", "steel", 100);
    let rep_wh = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::BuildFacility {
            plot_id,
            building_type: "warehouse".to_string(),
        }],
    )]);
    assert_eq!(rep_wh.rejected_intents, 0);
    for _ in 0..15 {
        world.step_tick(vec![]);
    }
    assert_eq!(world.ground_storage_capacity("seller", "P1"), 30_000);

    // ListLand requires empty plot (no buildings); buy empty plot on P1, list it, then buyer purchases it
    let empty_slot = world
        .planet_public_tiles("P1")
        .unwrap()
        .into_iter()
        .find(|t| t.status == "unclaimed")
        .unwrap()
        .slot_id;
    let rep_buy = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::BuyPlot {
            planet_id: "P1".to_string(),
            slot_id: Some(empty_slot),
            listing_id: None,
        }],
    )]);
    assert_eq!(rep_buy.rejected_intents, 0);
    let sell_plot_id = *world.companies["seller"].plots.last().unwrap();
    let rep_list = world.step_tick(vec![(
        "seller".to_string(),
        vec![Intent::ListLand {
            plot_id: sell_plot_id,
            price: to_money(2_500.0),
        }],
    )]);
    assert_eq!(rep_list.rejected_intents, 0);
    let lid = world.planets["P1"]
        .land_listings
        .iter()
        .find(|l| l.plot_id == sell_plot_id)
        .unwrap()
        .listing_id;
    let rep_take = world.step_tick(vec![(
        "buyer".to_string(),
        vec![Intent::BuyPlot {
            planet_id: "P1".to_string(),
            slot_id: None,
            listing_id: Some(lid),
        }],
    )]);
    assert_eq!(rep_take.rejected_intents, 0);
    assert_eq!(world.plots[&sell_plot_id].owner_id.as_deref(), Some("buyer"));
    assert_eq!(world.conservation_error(), 0);
}
