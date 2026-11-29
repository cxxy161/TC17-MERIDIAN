use std::path::PathBuf;
use std::sync::Arc;

use meridian_core::{ProductionCatalog, World};
use meridian_sandbox::{
    run_player_tick, ConsoleLevel, NpcGenome, PlayerRunConfig, PlayerScriptBundle, SimulationRunner,
};

fn load_catalog() -> ProductionCatalog {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let json_path = manifest_dir
        .join("..")
        .join("..")
        .join("..")
        .join("data")
        .join("production.json");
    ProductionCatalog::load_from_file(&json_path).expect("load data/production.json")
}

#[test]
fn test_player_script_api_multimodule_memory_store_and_intents() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);
    world
        .spawn_company("p_js", "Alpha JS", true, "mining_ind", "P1", 10_000.0)
        .expect("spawn player");
    world.companies.get_mut("p_js").unwrap().add_ground_qty("P1", "ore", 20);

    let bundle = PlayerScriptBundle::single_main(
        r#"
        const helper = require('./helper');
        module.exports.loop = function () {
            Memory.runs = (Memory.runs || 0) + 1;

            // Validate script constants & dynamic RESOURCES_ALL
            if (OK !== 0 || MONEY_SCALE !== 10000 || RESOURCE_POWER !== 'power' || !Array.isArray(RESOURCES_ALL)) {
                throw new Error('Missing script constants');
            }

            // Validate Store Proxy returning 0 for valid unstocked items
            const p1 = Game.planets['P1'];
            if (p1.groundStore[RESOURCE_STEEL] !== 0) {
                throw new Error('Expected Store proxy to return 0 for unstocked valid item');
            }
            if (p1.groundStore.power <= 0) {
                throw new Error('Expected starter power on P1 groundStore');
            }
            if (!p1.stationId || !Game.stations[p1.stationId] || !Game.systems[p1.systemId]) {
                throw new Error('Expected planet.stationId, Game.stations, and Game.systems');
            }

            // Validate lazy Market/Map & Catalog API
            const q = Game.market.quote(p1.stationId, RESOURCE_STEEL);
            const r = Game.catalog.recipes['steel_electric'];
            const route = Game.map.calcRoute('P1', p1.stationId);
            const tiles = Game.map.getLandPlots('P1');
            if (!Array.isArray(tiles) || tiles.length < 10) {
                throw new Error('Expected Game.map.getLandPlots(P1) to return planet surface grid');
            }
            const freeTile = tiles.find((t) => t.status === 'unclaimed');
            if (!freeTile || typeof freeTile.slotId !== 'number' || typeof freeTile.lat !== 'number') {
                throw new Error('Expected unclaimed tile with slotId and lat/lon');
            }
            console.log('tick', Game.time, 'steel_last', q && q.lastPrice, 'route', route && route.ticks, 'kind', route && route.kind, 'freeSlot', freeTile.slotId);

            if (!r || r.id !== 'steel_electric' || !Array.isArray(Game.catalog.recipesByBuilding[r.buildingId])) {
                throw new Error('Expected Game.catalog.recipes and recipesByBuilding');
            }

            // Emit valid Intents cleanly using helper module
            const res = helper.stepOrdersAndShip(Game);
            Memory.lastCodes = res;
        };
    "#,
    )
    .with_module(
        "helper",
        r#"
        exports.stepOrdersAndShip = function (Game) {
            const codes = [];
            const ships = Object.values(Game.ships);
            if (ships.length > 0 && !ships[0].isBusy && ships[0].location === 'P1') {
                codes.push(ships[0].dispatch('ST:P1', { ore: 5 }));
                // Second dispatch in the same tick must be caught by shadow state -> ERR_BUSY (-4)
                codes.push(ships[0].dispatch('ST:P2', { ore: 1 }));
            }
            // Invalid recipe returns ERR_NOT_FOUND (-5)
            const blds = Object.values(Game.buildings);
            if (blds.length > 0) {
                codes.push(blds[0].setRecipe('nonexistent_recipe'));
            }
            codes.push(Game.market.createOrder({
                type: ORDER_BUY,
                resourceType: RESOURCE_ORE,
                price: 3.5,
                totalAmount: 4,
                stationId: 'ST:HUB',
            }));
            codes.push(Game.bank.deposit(100));
            const targetTile = (Game.map.getLandPlots('P1') || []).find((t) => t.status === 'unclaimed');
            if (targetTile) {
                codes.push(Game.map.buyPlot('P1', targetTile.slotId));
            }
            // Missing slotId should return ERR_INVALID_ARGS (-10)
            codes.push(Game.map.buyPlot('P1'));
            return codes;
        };
    "#,
    );

    let mut runner = SimulationRunner::new(PlayerRunConfig::default());
    runner.set_player_script("p_js", bundle);

    // Tick 1
    let rep1 = runner.step_world(&mut world);
    let out1 = runner.last_player_outputs.get("p_js").expect("player output 1");
    assert!(out1.error.is_none(), "unexpected JS error: {:?}", out1.error);
    assert!(!out1.timed_out);
    assert!(!out1.oom);
    assert_eq!(out1.intents.len(), 4, "expected DispatchShip + CreateOrder + BankOp + BuyPlot");
    assert_eq!(rep1.rejected_intents, 0);
    assert_eq!(world.conservation_error(), 0);
    assert!(out1.logs.iter().any(|l| l.message.contains("tick 0")));
    assert_eq!(world.companies["p_js"].plots.len(), 2, "expected player to own starter + purchased positional plot");

    let mem1: serde_json::Value = serde_json::from_str(&out1.memory_json).unwrap();
    assert_eq!(mem1["runs"], 1);
    assert_eq!(mem1["lastCodes"], serde_json::json!([0, -4, -5, 0, 0, 0, -10]));

    // Tick 2 confirms Memory persistence
    runner.step_world(&mut world);
    let out2 = runner.last_player_outputs.get("p_js").expect("player output 2");
    assert!(out2.error.is_none());
    let mem2: serde_json::Value = serde_json::from_str(&out2.memory_json).unwrap();
    assert_eq!(mem2["runs"], 2);
}

#[test]
fn test_infinite_loop_timeout_rolls_back_intents_and_memory() {
    let catalog = Arc::new(load_catalog());
    let mut world = World::new_standard((*catalog).clone());
    world
        .spawn_company("p_loop", "Infinite Corp", true, "agri_bio", "P2", 5_000.0)
        .expect("spawn");
    let snap = Arc::new(world.snapshot_for("p_loop").unwrap());

    let bundle = Arc::new(PlayerScriptBundle::single_main(
        r#"
        module.exports.loop = function () {
            Memory.corrupted = true;
            Game.bank.deposit(50);
            while (true) {}
        };
    "#,
    ));

    let cfg = PlayerRunConfig {
        cpu_limit_ms: 5,
        ..Default::default()
    };
    let prev_mem = r#"{"ok":true}"#;
    let out = run_player_tick(snap, catalog, bundle, prev_mem, &cfg);

    assert!(out.timed_out, "expected infinite loop to hit interrupt timeout");
    assert!(out.error.is_some());
    assert!(
        out.intents.is_empty(),
        "timed out script must discard uncommitted intents"
    );
    assert_eq!(
        out.memory_json, prev_mem,
        "timed out script must preserve previous Memory intact"
    );
}

#[test]
fn test_oom_protection_and_console_flood_cap() {
    let catalog = Arc::new(load_catalog());
    let mut world = World::new_standard((*catalog).clone());
    world
        .spawn_company("p_mem", "Leak Corp", true, "env_recycle", "P2", 5_000.0)
        .expect("spawn");
    let snap = Arc::new(world.snapshot_for("p_mem").unwrap());

    // 1. Console flood cap (200 lines max + truncation warning)
    let flood_bundle = Arc::new(PlayerScriptBundle::single_main(
        r#"
        module.exports.loop = function () {
            for (let i = 0; i < 400; i++) {
                console.log('line-' + i);
            }
        };
    "#,
    ));
    let out_flood = run_player_tick(
        Arc::clone(&snap),
        Arc::clone(&catalog),
        flood_bundle,
        "{}",
        &PlayerRunConfig {
            cpu_limit_ms: 50,
            ..Default::default()
        },
    );
    assert!(out_flood.error.is_none(), "{:?}", out_flood.error);
    assert_eq!(out_flood.logs.len(), 201); // 200 lines + 1 warning
    assert_eq!(out_flood.logs.last().unwrap().level, ConsoleLevel::Warn);

    // 2. Heap 4MB OOM cap
    let oom_bundle = Arc::new(PlayerScriptBundle::single_main(
        r#"
        module.exports.loop = function () {
            const arr = [];
            for (let i = 0; i < 100000; i++) {
                arr.push(new Array(1024).fill(i));
            }
        };
    "#,
    ));
    let out_oom = run_player_tick(
        snap,
        catalog,
        oom_bundle,
        "{}",
        &PlayerRunConfig {
            memory_limit_bytes: 4 * 1024 * 1024,
            cpu_limit_ms: 100,
            ..Default::default()
        },
    );
    assert!(out_oom.error.is_some(), "expected OOM error");
    assert!(out_oom.oom, "expected oom flag true, got: {:?}", out_oom.error);
    assert!(out_oom.intents.is_empty());
}

#[test]
fn test_parallel_runner_with_npcs_preserves_conservation() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);

    let mut runner = SimulationRunner::new(PlayerRunConfig {
        cpu_limit_ms: 20,
        ..Default::default()
    });

    world
        .spawn_company("player_main", "Player Corp", true, "mining_ind", "P1", 10_000.0)
        .unwrap();
    runner.set_player_script(
        "player_main",
        PlayerScriptBundle::single_main(
            r#"
            module.exports.loop = function () {
                const ship = Object.values(Game.ships)[0];
                if (ship && !ship.isBusy && ship.location === 'P1' && Game.planets['P1'].groundStore.ore > 0) {
                    ship.dispatch('ST:P1', { ore: Math.min(10, Game.planets['P1'].groundStore.ore) });
                }
                const st = Game.stations['ST:P1'];
                if (st && st.store.ore > 0) {
                    Game.market.createOrder({
                        type: ORDER_SELL,
                        resourceType: RESOURCE_ORE,
                        price: 2.2,
                        totalAmount: st.store.ore,
                        stationId: 'ST:P1',
                    });
                }
            };
        "#,
        ),
    );

    let profs = ["env_recycle", "agri_bio", "mining_ind"];
    let planets = ["P2", "P2", "P1"];
    for idx in 0..6 {
        let cid = format!("npc_{idx}");
        world
            .spawn_company(
                &cid,
                format!("NPC-{idx}"),
                false,
                profs[idx % 3],
                planets[idx % 3],
                8_000.0,
            )
            .unwrap();
        runner.register_npc(&cid, NpcGenome::from_seed(1000 + idx as u64));
    }

    for _ in 0..40 {
        let rep = runner.step_world(&mut world);
        assert_eq!(
            world.conservation_error(),
            0,
            "conservation drifted at tick {}",
            rep.tick
        );
    }

    let p_out = &runner.last_player_outputs["player_main"];
    assert!(p_out.error.is_none(), "player JS error: {:?}", p_out.error);
}

#[test]
fn test_npc_ecosystem_sustains_active_market_volume() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);
    let mut runner = SimulationRunner::new(PlayerRunConfig::default());

    let cohort = [
        ("env_recycle", "P2"),
        ("env_recycle", "P2"),
        ("env_recycle", "P2"),
        ("env_recycle", "P3"),
        ("agri_bio", "P2"),
        ("agri_bio", "P2"),
        ("agri_bio", "P2"),
        ("agri_bio", "P3"),
        ("mining_ind", "P1"),
        ("mining_ind", "P1"),
        ("mining_ind", "P3"),
        ("mining_ind", "P2"),
    ];
    for (i, (prof, planet)) in cohort.iter().enumerate() {
        let cid = format!("npc_{i:02}");
        world
            .spawn_company(&cid, format!("Auto-{prof}-{i:02}"), false, prof, planet, 8_000.0)
            .unwrap();
        runner.register_npc(cid, NpcGenome::from_seed(7000 + i as u64 * 97));
    }

    let mut total_fills = 0usize;
    let mut total_qty = 0u64;
    let mut item_counts: std::collections::BTreeMap<String, (usize, u64)> =
        std::collections::BTreeMap::new();
    let mut station_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut unique_items = std::collections::HashSet::new();
    for _ in 0..240 {
        let rep = runner.step_world(&mut world);
        assert_eq!(world.conservation_error(), 0, "conservation drift at tick {}", rep.tick);
        total_fills += rep.fills.len();
        for f in &rep.fills {
            total_qty += f.qty as u64;
            unique_items.insert(f.item_id.clone());
            let e = item_counts.entry(f.item_id.clone()).or_insert((0, 0));
            e.0 += 1;
            e.1 += f.qty as u64;
            *station_counts.entry(f.station_id.clone()).or_insert(0) += 1;
        }
    }
    println!(
        "240-tick NPC market telemetry: fills={total_fills}, qty={total_qty}, stations={station_counts:?}, items={item_counts:?}"
    );

    assert!(
        total_fills >= 40,
        "expected healthy NPC market trading across 240 ticks, got only {total_fills} fills ({unique_items:?})"
    );
    assert!(
        unique_items.len() >= 3,
        "expected multiple distinct commodities traded, got {:?}",
        unique_items
    );
}

#[test]
fn test_public_company_queries_omit_secrets() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);
    world.spawn_company("p1", "Player Co", true, "mining_ind", "P1", 10_000.0).unwrap();
    world.spawn_company("npc_riv", "Vexor Dynamics", false, "agri_bio", "P2", 12_345.0).unwrap();

    // Give rival an open order and a debt via planet bank to verify debt is hidden while netLiquid reflects it
    let npc = world.companies.get_mut("npc_riv").unwrap();
    npc.savings = meridian_core::to_money(1_000.0);
    npc.debt = meridian_core::to_money(500.0);

    let mut runner = SimulationRunner::new(PlayerRunConfig::default());
    runner.set_player_script(
        "p1",
        PlayerScriptBundle::single_main(
            r#"
            module.exports.loop = function() {
              const list = Game.map.listCompanies({ query: 'Vexor' });
              if (list.length !== 1) throw new Error('expected 1 search result, got ' + list.length);
              const row = list[0];
              if (row.id !== 'npc_riv') throw new Error('wrong company id: ' + row.id);
              if (Math.abs(row.netLiquid - 12845) > 0.01) {
                throw new Error('expected netLiquid=12845, got ' + row.netLiquid);
              }
              for (const forbidden of ['profession', 'cash', 'savings', 'debt', 'groundInv', 'stationInv']) {
                if (forbidden in row) throw new Error('summary leaked forbidden field: ' + forbidden);
              }

              const detail = Game.map.getCompany('npc_riv');
              if (!detail || detail.id !== 'npc_riv') throw new Error('missing detail');
              if (detail.plots.length < 1) throw new Error('expected rival plots');
              for (const forbidden of ['profession', 'cash', 'savings', 'debt', 'groundInv', 'stationInv', 'ships']) {
                if (forbidden in detail) throw new Error('detail leaked forbidden field: ' + forbidden);
              }
              if (Game.map.getCompany('nonexistent') !== null) {
                throw new Error('unknown company should return null');
              }
              Memory.verified = true;
            };
        "#,
        ),
    );

    runner.step_world(&mut world);
    let out = &runner.last_player_outputs["p1"];
    assert!(out.error.is_none(), "JS verification failed: {:?}", out.error);
    let mem: serde_json::Value = serde_json::from_str(&out.memory_json).unwrap();
    assert_eq!(mem["verified"], true);
}

#[test]
fn test_vm_reuse_lazy_listings_split_timing_and_dirty_reset() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);
    world
        .spawn_company("p_vm", "VM Reuse Corp", true, "mining_ind", "P1", 10_000.0)
        .unwrap();
    world
        .spawn_company("npc_vm", "NPC Timer", false, "env_recycle", "P2", 8_000.0)
        .unwrap();

    // Create a secondary land listing on P1 to test lazy p.landListings getter
    let pid = world.companies["p_vm"].plots[0];
    let lid = 999_001u64;
    world.planets.get_mut("P1").unwrap().land_listings.push(
        meridian_core::LandListing {
            listing_id: lid,
            plot_id: pid,
            seller_id: "BANK".to_string(),
            ask_price: meridian_core::to_money(500.0),
            listed_tick: 0,
            debt_recovery: 0,
        },
    );

    let mut runner = SimulationRunner::new(PlayerRunConfig {
        cpu_limit_ms: 10,
        ..Default::default()
    });
    runner.register_npc("npc_vm", NpcGenome::from_seed(7));
    runner.set_player_script(
        "p_vm",
        PlayerScriptBundle::single_main(
            r#"
            let warmHits = 0;
            module.exports.loop = function () {
              warmHits += 1;
              Memory.warmHits = warmHits;
              Memory.tickSeen = Game.time;
              Memory.listingsCount = Game.planets['P1'].landListings.length;
              Memory.listingPrice = Game.planets['P1'].landListings[0].price;
              Memory.cash = Game.company.cash;
              if (Game.cpu.limit !== 10) {
                throw new Error('unexpected cpu limit: ' + Game.cpu.limit);
              }
            };
        "#,
        ),
    );

    runner.step_world(&mut world);
    assert!(runner.last_timing.npc_ms > 0.0 || runner.last_timing.players_ms > 0.0);
    assert!(
        (runner.last_timing.actors_ms - (runner.last_timing.npc_ms + runner.last_timing.players_ms))
            .abs()
            < 1e-6
    );
    let out1 = &runner.last_player_outputs["p_vm"];
    assert!(out1.error.is_none(), "tick1 error: {:?}", out1.error);
    let m1: serde_json::Value = serde_json::from_str(&out1.memory_json).unwrap();
    assert_eq!(m1["warmHits"], 1);
    assert_eq!(m1["listingsCount"], 1);
    assert!(runner.players["p_vm"].vm.is_some(), "healthy VM must stay cached");

    // Tick 2 reuses the warm VM without recompiling module
    runner.step_world(&mut world);
    let out2 = &runner.last_player_outputs["p_vm"];
    assert!(out2.error.is_none(), "tick2 error: {:?}", out2.error);
    let m2: serde_json::Value = serde_json::from_str(&out2.memory_json).unwrap();
    assert_eq!(m2["warmHits"], 2, "warm VM should retain module cache across ticks");

    // Timeout destroys dirty VM and rolls back Memory cleanly
    runner.set_player_script(
        "p_vm",
        PlayerScriptBundle::single_main(
            r#"
            module.exports.loop = function () {
              Memory.warmHits = 999;
              while (true) {}
            };
        "#,
        ),
    );
    assert!(runner.players["p_vm"].vm.is_none(), "script edit must invalidate cached VM");
    runner.step_world(&mut world);
    let out3 = &runner.last_player_outputs["p_vm"];
    assert!(out3.timed_out);
    assert!(runner.players["p_vm"].vm.is_none(), "timed-out VM must be dropped");
    let m3: serde_json::Value = serde_json::from_str(&out3.memory_json).unwrap();
    assert_eq!(m3["warmHits"], 2, "Memory must roll back to last healthy tick");
}

#[test]
fn test_v2_sites_shadow_checks_last_tick_and_console_eval() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);
    world
        .spawn_company("p_v2", "V2 Tester", true, "mining_ind", "P1", 15_000.0)
        .unwrap();
    world
        .spawn_company("npc_fast", "Fast Buyer", false, "mining_ind", "P1", 15_000.0)
        .unwrap();

    // Give p_v2 enough materials on P1 to fill the plot cleanly
    let build_cost = world.catalog.buildings["mine_smelter"].build_cost.clone();
    let comp = world.companies.get_mut("p_v2").unwrap();
    for req in &build_cost {
        comp.add_ground_qty("P1", &req.item, (req.qty * 10) as i64);
    }

    let mut runner = SimulationRunner::new(PlayerRunConfig::default());
    runner.set_player_script(
        "p_v2",
        PlayerScriptBundle::single_main(
            r#"
            module.exports.loop = function () {
                if (Game.time === 0) {
                    // Non-home bank must reject synchronously -> ERR_INVALID_TARGET (-7)
                    Memory.bankNonHome = Game.bank.deposit(10, 'P2');
                    // Home bank succeeds
                    Memory.bankHome = Game.bank.deposit(20, 'P1');
                    const plot = Object.values(Game.plots)[0];
                    let built = 0;
                    while (plot.build('mine_smelter') === OK) {
                        built += 1;
                    }
                    Memory.builtCount = built;
                    Memory.buildOver = plot.build('mine_smelter'); // should hit ERR_FULL (-8)
                } else {
                    const sites = Object.values(Game.sites);
                    Memory.sitesCount = sites.length;
                    const plot = Object.values(Game.plots)[0];
                    Memory.plotSitesCount = plot.sites.length;
                    Memory.firstSiteTicks = sites[0] ? sites[0].ticksRemaining : -1;
                    Memory.objLookupOk = !!(sites[0] && Game.getObjectById(sites[0].id));
                }
            };
        "#,
        ),
    );

    let rep1 = runner.step_world(&mut world);
    assert_eq!(rep1.rejected_intents, 0);
    let out1 = &runner.last_player_outputs["p_v2"];
    assert!(out1.error.is_none(), "tick1 err: {:?}", out1.error);
    let m1: serde_json::Value = serde_json::from_str(&out1.memory_json).unwrap();
    assert_eq!(m1["bankNonHome"], -7);
    assert_eq!(m1["bankHome"], 0);
    assert!(m1["builtCount"].as_u64().unwrap() >= 1);
    assert_eq!(m1["buildOver"], -8, "shadow plot slots must prevent false OK");

    runner.step_world(&mut world);
    let out2 = &runner.last_player_outputs["p_v2"];
    assert!(out2.error.is_none(), "tick2 err: {:?}", out2.error);
    let m2: serde_json::Value = serde_json::from_str(&out2.memory_json).unwrap();
    assert_eq!(m2["sitesCount"], m1["builtCount"]);
    assert_eq!(m2["sitesCount"], m2["plotSitesCount"]);
    assert_eq!(m2["objLookupOk"], true);

    // Console eval uses the exact same QuickJS Game & Memory
    let eval_out = runner
        .eval_console(
            &world,
            "p_v2",
            "Memory.consoleCheck = Object.keys(Game.sites).length; Game.catalog.recipesByBuilding['mine_smelter']",
        )
        .expect("console eval");
    assert!(eval_out.error.is_none(), "console err: {:?}", eval_out.error);
    assert!(eval_out.memory_changed);
    assert!(eval_out.result_json.contains("mine_ore"));

    // Verify lastTick.rejected delivers rejection feedback if settlement rejects an extra manual intent
    runner.extra_intents.entry("p_v2".to_string()).or_default().push(
        meridian_core::Intent::BankOp {
            planet_id: "P2".to_string(),
            op: meridian_core::BankOpKind::Deposit,
            amount: 100,
        },
    );
    let rep3 = runner.step_world(&mut world);
    assert_eq!(rep3.rejected_intents, 1);
    let eval_last = runner
        .eval_console(&world, "p_v2", "Game.lastTick.rejected")
        .expect("read rejected");
    assert!(eval_last.error.is_none(), "{:?}", eval_last.error);
    assert!(eval_last.result_json.contains("home planet"));

    // Empty-cargo dispatch (return trip) returns OK and sets ship in flight
    let eval_empty_ship = runner
        .eval_console(&world, "p_v2", "Object.values(Game.ships)[0].dispatch('ST:P1')")
        .expect("empty ship dispatch");
    assert!(eval_empty_ship.error.is_none(), "{:?}", eval_empty_ship.error);
    assert!(eval_empty_ship.result_json.contains("\"value\":0"), "got {}", eval_empty_ship.result_json);
    assert_eq!(eval_empty_ship.intents.len(), 1);
}

#[test]
fn test_cpu_bucket_burst_cap_and_refill() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);
    world
        .spawn_company("p_bucket", "Bucket Corp", true, "mining_ind", "P1", 5_000.0)
        .unwrap();

    let mut runner = SimulationRunner::new(PlayerRunConfig {
        cpu_limit_ms: 8,
        ..Default::default()
    });
    assert_eq!(runner.config.cpu_bucket_limit_ms(), 40.0);

    // Burst past 8ms base limit (~18ms) should succeed inside the 5x (40ms) bucket and drain it.
    runner.set_player_script(
        "p_bucket",
        PlayerScriptBundle::single_main(
            r#"
            module.exports.loop = function () {
              Memory.limit = Game.cpu.limit;
              Memory.bucketStart = Game.cpu.bucket;
              Memory.bucketLimit = Game.cpu.bucketLimit;
              Memory.tickLimit = Game.cpu.tickLimit;
              while (Game.cpu.getUsed() < 18) {}
            };
        "#,
        ),
    );
    runner.step_world(&mut world);
    let out_burst = &runner.last_player_outputs["p_bucket"];
    assert!(out_burst.error.is_none(), "burst should not time out: {:?}", out_burst.error);
    assert!(!out_burst.timed_out);
    assert!(out_burst.cpu_used_ms >= 17.5, "used={}", out_burst.cpu_used_ms);
    let m: serde_json::Value = serde_json::from_str(&out_burst.memory_json).unwrap();
    assert_eq!(m["limit"], 8);
    assert_eq!(m["bucketStart"], 40.0);
    assert_eq!(m["bucketLimit"], 40.0);
    assert_eq!(m["tickLimit"], 40.0);
    assert!(
        out_burst.cpu_bucket_ms < 32.0,
        "expected bucket drain after ~18ms vs 8ms base, got {}",
        out_burst.cpu_bucket_ms
    );

    // Subsequent lightweight ticks refill the bucket, capped at 5x base limit (40ms).
    let bucket_after_burst = out_burst.cpu_bucket_ms;
    runner.set_player_script(
        "p_bucket",
        PlayerScriptBundle::single_main("module.exports.loop = function () {};"),
    );
    for _ in 0..5 {
        runner.step_world(&mut world);
    }
    let out_refill = &runner.last_player_outputs["p_bucket"];
    assert!(
        out_refill.cpu_bucket_ms > bucket_after_burst,
        "expected bucket refill from {} to increase, got {}",
        bucket_after_burst,
        out_refill.cpu_bucket_ms
    );
    assert!(
        out_refill.cpu_bucket_ms <= 40.0,
        "bucket must never exceed 5x limit (40.0), got {}",
        out_refill.cpu_bucket_ms
    );
}

#[test]
fn test_quote_returns_orders_and_errors_include_module_filename_and_line() {
    let catalog = load_catalog();
    let mut world = World::new_standard(catalog);
    world
        .spawn_company("p_q", "Quote Corp", true, "mining_ind", "P1", 10_000.0)
        .unwrap();
    world
        .spawn_company("p_seller", "Seller Corp", false, "mining_ind", "P1", 10_000.0)
        .unwrap();
    world.companies.get_mut("p_seller").unwrap().add_station_qty("ST:P1", "ore", 25);
    world.step_tick(vec![(
        "p_seller".to_string(),
        vec![meridian_core::Intent::CreateOrder {
            station_id: "ST:P1".to_string(),
            side: meridian_core::OrderSide::Sell,
            item_id: "ore".to_string(),
            qty: 10,
            price: meridian_core::to_money(4.2),
        }],
    )]);

    let mut runner = SimulationRunner::new(PlayerRunConfig {
        cpu_limit_ms: 20,
        ..Default::default()
    });
    let mut mods = std::collections::BTreeMap::new();
    mods.insert(
        "main".to_string(),
        r#"const helper = require('helper');
module.exports.loop = function () {
  const q = Game.market.quote('ST:P1', 'ore');
  Memory.askCount = q.asks.length;
  Memory.firstAskPrice = q.asks[0].price;
  Memory.firstAskOwner = q.asks[0].ownerId;
};"#
        .to_string(),
    );
    mods.insert(
        "helper".to_string(),
        "// line 1\n// line 2\nexports.fail = function () {\n  throw new Error('boom-here');\n};\n"
            .to_string(),
    );
    runner.set_player_script("p_q", PlayerScriptBundle { modules: mods });
    runner.step_world(&mut world);
    let out = &runner.last_player_outputs["p_q"];
    assert!(out.error.is_none(), "{:?}", out.error);
    let m: serde_json::Value = serde_json::from_str(&out.memory_json).unwrap();
    assert_eq!(m["askCount"], 1);
    assert_eq!(m["firstAskPrice"], 4.2);
    assert_eq!(m["firstAskOwner"], "p_seller");

    // Verify thrown error inside helper.js reports exact filename and line number
    let mut mods_err = std::collections::BTreeMap::new();
    mods_err.insert(
        "main".to_string(),
        "const helper = require('helper');\nmodule.exports.loop = function () {\n  helper.fail();\n};"
            .to_string(),
    );
    mods_err.insert(
        "helper".to_string(),
        "// line 1\n// line 2\nexports.fail = function () {\n  throw new Error('boom-here');\n};\n"
            .to_string(),
    );
    runner.set_player_script("p_q", PlayerScriptBundle { modules: mods_err });
    runner.step_world(&mut world);
    let err_txt = runner.last_player_outputs["p_q"].error.as_deref().unwrap_or("");
    assert!(
        err_txt.contains("helper.js:4"),
        "expected error stack to contain helper.js:4, got:\n{err_txt}"
    );
}
