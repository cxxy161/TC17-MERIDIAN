import React, { useCallback, useMemo, useState } from 'react';
import { AlertTriangle, ArrowDown, ArrowUp, Pin } from 'lucide-react';
import type { PaneProps } from '../layout/paneRegistry';
import { useCatalogIndex, useWorldIndex } from '../entities/hooks';
import { useGameStore } from '../store/useGameStore';
import { SearchSelect, type PickerOption } from '../components/SearchSelect';
import type { BuildingDef, BuildingView, PlotView, RecipeDef, SiteView } from '../types/meridian';
import { READ_ONLY_OBSERVATION_MODE } from '../types/meridian';

type FactoryRow =
  | { kind: 'building'; plot: PlotView; building: BuildingView }
  | { kind: 'site'; plot: PlotView; site: SiteView }
  | { kind: 'slot'; plot: PlotView };

/**
 * Factory lines for exactly ONE planet, chosen through a searchable picker.
 *
 * The old version built a planet pill-button wall, hard-coded one furnace id as the build type,
 * and re-filtered the whole recipe catalog inside every building render (O(B×R) per tick). The
 * planet and the pending build type live in `params`; the building/recipe pickers are the shared
 * `SearchSelect`; recipes come from the prebuilt `recipesByBuilding` index.
 */
const PINNED_STORAGE_KEY = 'meridian.factory.pinned.v1';
const ORDER_STORAGE_KEY = 'meridian.factory.order.v1';
const SORT_STORAGE_KEY = 'meridian.factory.sort.v1';

type FactorySortMode = 'custom' | 'default' | 'tier_desc' | 'tier_asc' | 'name';
type FactoryCategoryFilter = 'all' | 'running' | 'stalled' | 'paused' | 'sites' | 'slots';

function loadNumberList(key: string): number[] {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x): x is number => typeof x === 'number') : [];
  } catch {
    return [];
  }
}

function loadSortMode(): FactorySortMode {
  try {
    const raw = localStorage.getItem(SORT_STORAGE_KEY);
    if (raw === 'custom' || raw === 'default' || raw === 'tier_desc' || raw === 'tier_asc' || raw === 'name') {
      return raw;
    }
  } catch {
    // ignore
  }
  return 'default';
}

export const FactoryPanel: React.FC<PaneProps> = ({ params, setParams, openTemp }) => {
  const catalog = useCatalogIndex();
  const world = useWorldIndex();
  const state = useGameStore((s) => s.state);
  const sendIntent = useGameStore((s) => s.sendIntent);
  const [confirmDemolishId, setConfirmDemolishId] = useState<number | null>(null);
  const [catFilter, setCatFilter] = useState<FactoryCategoryFilter>('all');
  const [typeFilter, setTypeFilter] = useState<string>('all');
  const [sortMode, setSortMode] = useState<FactorySortMode>(loadSortMode);
  const [pinnedIds, setPinnedIds] = useState<number[]>(() => loadNumberList(PINNED_STORAGE_KEY));
  const [customOrder, setCustomOrder] = useState<number[]>(() => loadNumberList(ORDER_STORAGE_KEY));

  const pinnedSet = useMemo(() => new Set(pinnedIds), [pinnedIds]);

  const togglePin = useCallback((buildingId: number) => {
    setPinnedIds((prev) => {
      const next = prev.includes(buildingId)
        ? prev.filter((id) => id !== buildingId)
        : [buildingId, ...prev];
      try {
        localStorage.setItem(PINNED_STORAGE_KEY, JSON.stringify(next));
      } catch {
        // ignore
      }
      return next;
    });
  }, []);

  const changeSortMode = useCallback((mode: FactorySortMode) => {
    setSortMode(mode);
    try {
      localStorage.setItem(SORT_STORAGE_KEY, mode);
    } catch {
      // ignore
    }
  }, []);

  const writable = !READ_ONLY_OBSERVATION_MODE;
  const planetId = params.planetId;
  const planet = world.planet(planetId);

  // Pending build type is an entity id, so it lives in params — never in useState. Defaulting to
  // the first catalog building is the documented default; an invalid deep-linked id is flagged.
  const buildTypeParam = params.buildingId;
  const buildTypeDef = buildTypeParam ? catalog.building(buildTypeParam) : undefined;
  const buildTypeInvalid = !!buildTypeParam && !buildTypeDef;
  const buildType = buildTypeDef?.id ?? catalog.buildings[0]?.id ?? null;
  const buildDef = buildType ? catalog.building(buildType) : undefined;

  const planetOptions = useMemo<PickerOption[]>(
    () =>
      world.planets.map((p) => ({
        id: p.id,
        label: p.name,
        sub: `T${p.wealth_tier} · 人口 ${Math.round(p.population).toLocaleString()} · 繁荣 ${p.prosperity.toFixed(2)}x · ${p.id}`,
        keywords: `${p.id} ${p.name} ${p.archetype}`,
        facets: { tier: String(p.wealth_tier) },
      })),
    [world.planets],
  );

  const planetFacets = useMemo(
    () => {
      const counts = new Map<number, number>();
      for (const p of world.planets) counts.set(p.wealth_tier, (counts.get(p.wealth_tier) ?? 0) + 1);
      return [
        {
          key: 'tier',
          label: '财富',
          values: [...counts.entries()]
            .sort((a, b) => a[0] - b[0])
            .map(([tier, count]) => ({ id: String(tier), label: `${tier} 级`, count })),
        },
      ];
    },
    [world.planets],
  );

  const buildingOptions = useMemo<PickerOption[]>(
    () =>
      catalog.buildings.map((b) => {
        const cost = b.build_cost.map((c) => `${catalog.itemName(c.item)}×${c.qty}`).join(' + ') || '免费';
        return {
          id: b.id,
          label: b.name,
          sub: `造价 ${cost} · ${b.slots_used} 槽位 · ${b.build_ticks} 回合 · ${catalog.professionName(b.profession)}`,
          keywords: `${b.id} ${b.profession} ${b.description} ${cost}`,
          facets: { profession: b.profession },
        };
      }),
    [catalog],
  );

  /** buildingId -> its recipes, prebuilt once instead of filtering the catalog per building row. */
  const recipeOptionsByBuilding = useMemo(() => {
    const map = new Map<string, PickerOption[]>();
    for (const [buildingId, recipes] of catalog.recipesByBuilding) {
      map.set(
        buildingId,
        recipes.map((r: RecipeDef) => {
          const ins = r.inputs.map((i) => `${catalog.itemName(i.item)}×${i.qty}`).join(' + ') || '—';
          const outs = r.outputs.map((o) => `${catalog.itemName(o.item)}×${o.qty}`).join(' + ') || '—';
          return {
            id: r.id,
            label: r.name,
            sub: `${ins} → ${outs}`,
            keywords: `${r.id} ${r.cycle_ticks}回合`,
          };
        }),
      );
    }
    return map;
  }, [catalog]);

  /** Plots owned on this planet, and their buildings, both derived once per state change. */
  const plots = useMemo(
    () =>
      (state?.player_snapshot?.company.plots ?? [])
        .filter((pl) => pl.planet_id === planetId)
        .sort((a, b) => a.id - b.id),
    [state, planetId],
  );

  const buildingsByPlot = useMemo(() => {
    const map = new Map<number, BuildingView[]>();
    for (const b of state?.player_snapshot?.company.buildings ?? []) {
      if (b.planet_id !== planetId) continue;
      const list = map.get(b.plot_id);
      if (list) list.push(b);
      else map.set(b.plot_id, [b]);
    }
    return map;
  }, [state, planetId]);

  const sitesByPlot = useMemo(() => {
    const map = new Map<number, SiteView[]>();
    for (const s of state?.player_snapshot?.company.sites ?? []) {
      if (s.planet_id !== planetId) continue;
      const list = map.get(s.plot_id);
      if (list) list.push(s);
      else map.set(s.plot_id, [s]);
    }
    return map;
  }, [state, planetId]);

  const ownedBuildingTypes = useMemo(() => {
    const counts = new Map<string, number>();
    for (const list of buildingsByPlot.values()) {
      for (const b of list) {
        counts.set(b.building_type, (counts.get(b.building_type) ?? 0) + 1);
      }
    }
    return Array.from(counts.entries()).sort((a, b) => a[0].localeCompare(b[0]));
  }, [buildingsByPlot]);

  const isBuildingStalled = useCallback(
    (b: BuildingView): boolean => {
      if (!b.active) return false;
      if (b.stall_reason) return true;
      if (b.progress !== 0) return false;
      const recipeDef = catalog.recipe(b.recipe_id);
      if (!recipeDef) return false;
      const groundStore = state?.player_snapshot?.planets?.[b.planet_id]?.ground_store ?? {};
      if (recipeDef.power_cost > 0 && (groundStore.power ?? 0) < recipeDef.power_cost) return true;
      return recipeDef.inputs.some((inp) => inp.item !== 'waste' && (groundStore[inp.item] ?? 0) < inp.qty);
    },
    [catalog, state],
  );

  const orderedBuildingIds = useMemo(() => {
    const allBuildings: BuildingView[] = [];
    for (const plot of plots) {
      for (const b of buildingsByPlot.get(plot.id) ?? []) {
        allBuildings.push(b);
      }
    }
    const orderIdx = new Map<number, number>();
    customOrder.forEach((id, i) => orderIdx.set(id, i));
    allBuildings.sort((a, b) => {
      const ap = pinnedSet.has(a.id) ? 0 : 1;
      const bp = pinnedSet.has(b.id) ? 0 : 1;
      if (ap !== bp) return ap - bp;
      if (sortMode === 'custom') {
        const ai = orderIdx.get(a.id) ?? Number.MAX_SAFE_INTEGER;
        const bi = orderIdx.get(b.id) ?? Number.MAX_SAFE_INTEGER;
        if (ai !== bi) return ai - bi;
        return a.id - b.id;
      }
      if (sortMode === 'tier_desc') return (b.tier ?? 1) - (a.tier ?? 1) || a.id - b.id;
      if (sortMode === 'tier_asc') return (a.tier ?? 1) - (b.tier ?? 1) || a.id - b.id;
      if (sortMode === 'name') {
        return catalog.buildingName(a.building_type).localeCompare(catalog.buildingName(b.building_type), 'zh-CN') || a.id - b.id;
      }
      return a.plot_id - b.plot_id || a.id - b.id;
    });
    return allBuildings.map((b) => b.id);
  }, [plots, buildingsByPlot, customOrder, pinnedSet, sortMode, catalog]);

  const moveBuilding = useCallback(
    (buildingId: number, dir: -1 | 1) => {
      if (sortMode !== 'custom') changeSortMode('custom');
      const base = [...orderedBuildingIds];
      const idx = base.indexOf(buildingId);
      const targetIdx = idx + dir;
      if (idx < 0 || targetIdx < 0 || targetIdx >= base.length) return;
      [base[idx], base[targetIdx]] = [base[targetIdx], base[idx]];
      setCustomOrder(base);
      try {
        localStorage.setItem(ORDER_STORAGE_KEY, JSON.stringify(base));
      } catch {
        // ignore
      }
    },
    [orderedBuildingIds, sortMode, changeSortMode],
  );

  const rows = useMemo<FactoryRow[]>(() => {
    const out: FactoryRow[] = [];
    const plotById = new Map<number, PlotView>();
    const buildingById = new Map<number, BuildingView>();
    for (const plot of plots) {
      plotById.set(plot.id, plot);
      for (const b of buildingsByPlot.get(plot.id) ?? []) {
        buildingById.set(b.id, b);
      }
    }

    if (catFilter !== 'sites' && catFilter !== 'slots') {
      for (const bid of orderedBuildingIds) {
        const building = buildingById.get(bid);
        if (!building) continue;
        const plot = plotById.get(building.plot_id);
        if (!plot) continue;
        if (typeFilter !== 'all' && building.building_type !== typeFilter) continue;
        if (catFilter === 'running' && (!building.active || isBuildingStalled(building))) continue;
        if (catFilter === 'stalled' && !isBuildingStalled(building)) continue;
        if (catFilter === 'paused' && building.active) continue;
        out.push({ kind: 'building', plot, building });
      }
    }

    if (typeFilter === 'all' && (catFilter === 'all' || catFilter === 'sites')) {
      for (const plot of plots) {
        for (const site of sitesByPlot.get(plot.id) ?? []) {
          out.push({ kind: 'site', plot, site });
        }
      }
    }
    if (typeFilter === 'all' && (catFilter === 'all' || catFilter === 'slots')) {
      for (const plot of plots) {
        if (plot.used_slots < plot.capacity) out.push({ kind: 'slot', plot });
      }
    }
    return out;
  }, [plots, buildingsByPlot, sitesByPlot, orderedBuildingIds, catFilter, typeFilter, isBuildingStalled]);

  const stats = useMemo(() => {
    let buildingCount = 0;
    let activeCount = 0;
    let siteCount = 0;
    for (const list of buildingsByPlot.values()) {
      buildingCount += list.length;
      activeCount += list.filter((b) => b.active).length;
    }
    for (const sites of sitesByPlot.values()) {
      siteCount += sites.length;
    }
    return { buildingCount, activeCount, siteCount };
  }, [buildingsByPlot, sitesByPlot]);

  const costText = (def: BuildingDef): string =>
    def.build_cost.map((c) => `${catalog.itemName(c.item)}×${c.qty}`).join(' + ') || '免费';

  const recipeIo = (r: RecipeDef): string => {
    const ins = r.inputs.map((i) => `${catalog.itemName(i.item)}×${i.qty}`).join(' + ') || '—';
    const outs = r.outputs.map((o) => `${catalog.itemName(o.item)}×${o.qty}`).join(' + ') || '—';
    return `${ins} → ${outs}`;
  };

  const planetPicker = (
    <SearchSelect
      options={planetOptions}
      value={planetId}
      onChange={(id) => setParams({ planetId: id })}
      facets={planetFacets}
      placeholder="搜索行星 / 编号…"
      emptyLabel="选择行星"
      className="max-w-[200px]"
    />
  );

  if (!planet) {
    return (
      <div className="h-full flex flex-col bg-[#202732] text-slate-200 overflow-hidden">
        <div className="px-2.5 py-1.5 border-b border-sky-500/10 bg-[#232a36] flex items-center gap-2 shrink-0 flex-wrap">
          {planetPicker}
          <span className="text-[11px] text-amber-300">
            {!world.ready
              ? '正在同步行星数据…'
              : planetId
                ? `行星「${planetId}」不存在（可能来自已移除的行星）`
                : '未选择行星'}
          </span>
        </div>
        <div className="flex-1 flex flex-col items-center justify-center gap-2 text-[11px] text-slate-500 px-4 text-center">
          <AlertTriangle className="w-5 h-5 text-amber-400/70" />
          <span>从上方选择器选一颗行星，查看该星球的地块与产线。</span>
        </div>
      </div>
    );
  }

  const renderBuilding = (plot: PlotView, b: BuildingView, insidePlotGroup = false) => {
    const pct = b.cycle_ticks > 0 ? Math.min(100, Math.round((b.progress / b.cycle_ticks) * 100)) : 0;
    const recipeOptions = recipeOptionsByBuilding.get(b.building_type) ?? [];
    const recipeDef = catalog.recipe(b.recipe_id);

    const groundStore = state?.player_snapshot?.planets?.[b.planet_id]?.ground_store ?? {};
    let stallReason = b.stall_reason ?? null;
    if (stallReason === null && b.active && b.progress === 0 && recipeDef) {
      const pwrHave = groundStore.power ?? 0;
      if (recipeDef.power_cost > 0 && pwrHave < recipeDef.power_cost) {
        stallReason = `地面电力不足（${pwrHave}/${recipeDef.power_cost}）`;
      } else {
        for (const inp of recipeDef.inputs) {
          if (inp.item === 'waste') continue;
          const have = groundStore[inp.item] ?? 0;
          if (have < inp.qty) {
            stallReason = `缺少 ${catalog.itemName(inp.item)}（${have}/${inp.qty}）`;
            break;
          }
        }
      }
    }
    const isStalled = b.active && !!stallReason;
    const isPinned = pinnedSet.has(b.id);

    return (
      <div
        key={b.id}
        className={`${
          insidePlotGroup
            ? 'border-t border-slate-800/70 px-2.5 py-1.5'
            : `border rounded-sm px-2.5 py-1.5 ${isStalled ? 'border-rose-500/45 bg-[#1b212b]' : 'border-slate-800/80 bg-[#1b212b]'}`
        } flex flex-col gap-1`}
      >
        <div className="flex items-center gap-2 min-w-0">
          <span
            className={`w-1 h-4 shrink-0 ${
              !b.active ? 'bg-slate-600' : isStalled ? 'bg-rose-400' : 'bg-emerald-400'
            }`}
          />
          <span className="text-[11px] font-medium text-slate-100 truncate">
            {catalog.buildingName(b.building_type)}{' '}
            <span className="text-[9px] mono text-amber-300/90">T{b.tier ?? 1}</span>{' '}
            <span className="text-[9px] mono text-slate-500">#{b.id}</span>
          </span>
          {!insidePlotGroup && (
            <span className="text-[9px] mono px-1 py-0 rounded-[2px] border border-slate-700/70 bg-[#151a22] text-slate-400 shrink-0">
              地块 #{plot.id} · {plot.terrain_name}
            </span>
          )}
          {(b.tier ?? 1) >= 3 && (
            <span
              className={`text-[9px] mono shrink-0 ${
                (b.durability ?? 100) <= 0
                  ? 'text-rose-400 font-semibold'
                  : (b.durability ?? 100) < 50
                    ? 'text-amber-300'
                    : 'text-slate-400'
              }`}
            >
              耐久 {(b.durability ?? 100).toFixed(0)}%
            </span>
          )}
          <div className="ml-auto flex items-center gap-1 shrink-0">
            <button
              type="button"
              onClick={() => togglePin(b.id)}
              title={isPinned ? '取消置顶' : '置顶此工厂'}
              className={`p-0.5 rounded-[2px] transition-colors ${
                isPinned ? 'text-amber-300 hover:text-amber-200' : 'text-slate-600 hover:text-slate-300'
              }`}
            >
              <Pin className="w-3 h-3" />
            </button>
            <button
              type="button"
              onClick={() => moveBuilding(b.id, -1)}
              title="上移排序"
              className="p-0.5 text-slate-600 hover:text-slate-200 transition-colors"
            >
              <ArrowUp className="w-3 h-3" />
            </button>
            <button
              type="button"
              onClick={() => moveBuilding(b.id, 1)}
              title="下移排序"
              className="p-0.5 text-slate-600 hover:text-slate-200 transition-colors"
            >
              <ArrowDown className="w-3 h-3" />
            </button>
            {writable ? (
              <>
                <SearchSelect
                  options={recipeOptions}
                  value={b.recipe_id}
                  onChange={(recipeId) =>
                    void sendIntent({ SetRecipe: { building_id: b.id, recipe_id: recipeId } })
                  }
                  placeholder="搜索配方…"
                  emptyLabel={catalog.recipeName(b.recipe_id)}
                  className="max-w-[180px]"
                />
                <button
                  onClick={() =>
                    void sendIntent({ ToggleBuilding: { building_id: b.id, active: !b.active } })
                  }
                  className={`pill-btn py-0 text-[10px] ${
                    b.active ? 'text-emerald-400 border-emerald-500/40' : 'text-slate-400'
                  }`}
                >
                  {b.active ? '运行中' : '已待机'}
                </button>
                {(b.tier ?? 1) >= 3 && (b.durability ?? 100) < 99.9 && (
                  <button
                    onClick={() => void sendIntent({ RepairBuilding: { building_id: b.id } })}
                    className={`pill-btn py-0 text-[10px] ${
                      (b.durability ?? 100) <= 0
                        ? 'text-amber-300 border-amber-400/60 bg-amber-500/15'
                        : 'text-sky-300 border-sky-500/40'
                    }`}
                  >
                    维修
                  </button>
                )}
                {confirmDemolishId === b.id ? (
                  <span className="ml-2 flex items-center gap-1 shrink-0">
                    <button
                      onClick={() => {
                        setConfirmDemolishId(null);
                        void sendIntent({ DemolishFacility: { plot_id: plot.id, building_id: b.id } });
                      }}
                      className="pill-btn py-0 px-1.5 text-[10px] bg-rose-500/25 border-rose-400 text-rose-100"
                    >
                      确认拆除
                    </button>
                    <button
                      onClick={() => setConfirmDemolishId(null)}
                      className="pill-btn py-0 px-1.5 text-[10px] text-slate-300"
                    >
                      取消
                    </button>
                  </span>
                ) : (
                  <button
                    onClick={() => setConfirmDemolishId(b.id)}
                    className="pill-btn py-0 ml-2 text-[10px] text-rose-400 hover:border-rose-400"
                  >
                    拆除
                  </button>
                )}
              </>
            ) : (
              <span className="text-[10px] px-1.5 py-0.5 bg-[#222935] border border-sky-500/25 text-sky-300">
                {catalog.recipeName(b.recipe_id)}
              </span>
            )}
          </div>
        </div>

        <div className="flex justify-between gap-2 text-[10px] text-slate-400 mono min-w-0">
          <span className="truncate">
            当前配方：{catalog.recipeName(b.recipe_id)} · {b.progress}/{b.cycle_ticks} 回合 ({pct}%)
          </span>
          <span className="shrink-0">地形效率 {b.efficiency.toFixed(2)}x</span>
        </div>

        <div className="flex items-center justify-between gap-2 text-[9px] min-w-0">
          <span className="text-slate-500 truncate">
            {recipeDef ? recipeIo(recipeDef) : '—'}
          </span>
          {isStalled ? (
            <span className="text-rose-300 font-medium shrink-0 truncate max-w-[55%]">
              停产：{stallReason}
              {b.idle_ticks && b.idle_ticks > 0 ? ` (${b.idle_ticks}t)` : ''}
            </span>
          ) : !b.active ? (
            <span className="text-slate-400 shrink-0">已手动待机</span>
          ) : null}
        </div>

        <div className="h-1 bg-slate-800">
          <div
            className={`h-full ${
              !b.active
                ? 'bg-slate-600'
                : isStalled
                  ? 'bg-rose-500/70'
                  : 'bg-gradient-to-r from-sky-400 to-emerald-400'
            }`}
            style={{ width: `${pct}%` }}
          />
        </div>
      </div>
    );
  };

  const renderSite = (plot: PlotView, site: SiteView, insidePlotGroup = false) => {
    const def = catalog.building(site.building_type);
    const totalTicks = def?.build_ticks ?? Math.max(1, site.ticks_remaining);
    const doneTicks = Math.max(0, totalTicks - site.ticks_remaining);
    const pct = totalTicks > 0 ? Math.min(100, Math.round((doneTicks / totalTicks) * 100)) : 0;
    const eff = plot.building_mods[site.building_type] ?? 1;

    return (
      <div
        key={`site-${site.id}`}
        className={`${
          insidePlotGroup
            ? 'border-t border-amber-500/25 px-2.5 py-1.5 bg-amber-500/[0.03]'
            : 'border border-amber-500/35 bg-[#1b212b] rounded-sm px-2.5 py-1.5'
        } flex flex-col gap-1`}
      >
        <div className="flex items-center gap-2 min-w-0">
          <span className="w-1 h-4 shrink-0 bg-amber-400" />
          <span className="text-[11px] font-medium text-amber-200 truncate">
            建造中 · {catalog.buildingName(site.building_type)}{' '}
            <span className="text-[9px] mono text-slate-500">工地 #{site.id}</span>
          </span>
          {!insidePlotGroup && (
            <span className="text-[9px] mono text-slate-500 truncate">
              地块 #{plot.id} · {plot.terrain_name}
            </span>
          )}
          <span className="ml-auto text-[10px] mono px-1.5 py-0.5 rounded-sm border border-amber-500/35 bg-amber-500/10 text-amber-200 shrink-0">
            预计 T#{site.finish_tick} 完工
          </span>
        </div>

        <div className="flex justify-between gap-2 text-[10px] text-slate-300 mono min-w-0">
          <span className="truncate">
            施工进度：{doneTicks}/{totalTicks} 回合 ({pct}%) · 还剩 {site.ticks_remaining} 回合
          </span>
          <span className="shrink-0 text-slate-400">地形效率 {eff.toFixed(2)}x</span>
        </div>

        <div className="text-[9px] text-slate-500 truncate">
          已占用 {def?.slots_used ?? 1} 槽位 · 完工后自动切换为运行中设施
        </div>

        <div className="h-1 bg-slate-800 rounded-full overflow-hidden">
          <div
            className="h-full bg-gradient-to-r from-amber-400 to-sky-400 transition-all"
            style={{ width: `${pct}%` }}
          />
        </div>
      </div>
    );
  };

  const renderSlot = (plot: PlotView, insidePlotGroup = false) => (
    <div
      key={`slot-${plot.id}`}
      className={`${
        insidePlotGroup
          ? 'border-t border-dashed border-slate-700/70 bg-[#161c24]/70 px-2.5 py-1.5'
          : 'border border-dashed border-slate-700/80 bg-[#1b212b]/60 rounded-sm px-2.5 py-1.5'
      } flex flex-col gap-1`}
    >
      <div className="flex flex-wrap items-center gap-2 min-w-0">
        {!insidePlotGroup && (
          <span className="text-[11px] text-slate-300 truncate">
            地块 #{plot.id} · {plot.terrain_name}
          </span>
        )}
        <span className="text-[9.5px] mono text-slate-400 shrink-0">
          剩余空槽 {plot.capacity - plot.used_slots}/{plot.capacity}
        </span>
        {writable ? (
          <div className="ml-auto flex items-center gap-1.5 shrink-0 flex-wrap">
            <SearchSelect
              options={buildingOptions}
              value={buildType}
              onChange={(id) => setParams({ buildingId: id })}
              facets={[{ key: 'profession', label: '职业', values: catalog.facets.profession }]}
              placeholder="选择要建造的建筑…"
              emptyLabel="选择建造类型"
              className="w-[175px]"
            />
            <button
              disabled={!buildType}
              onClick={() => {
                if (buildType) {
                  void sendIntent({
                    BuildFacility: { plot_id: plot.id, building_type: buildType },
                  });
                }
              }}
              className="cta-blue text-[10px] py-0.5 px-2.5 disabled:opacity-40 whitespace-nowrap"
            >
              建造
            </button>
          </div>
        ) : (
          <span className="ml-auto text-[9px] text-slate-500">纯代码观察模式：请在脚本中建造</span>
        )}
      </div>
      <span className="text-[9px] text-slate-500 truncate">
        {buildDef
          ? `造价 ${costText(buildDef)} · 占 ${buildDef.slots_used} 槽位 · ${buildDef.build_ticks} 回合 · ${catalog.professionName(buildDef.profession)}`
          : '选择要建造的建筑类型'}
      </span>
    </div>
  );

  return (
    <div className="h-full flex flex-col bg-[#202732] text-slate-200 overflow-hidden">
      <div className="px-2.5 py-1.5 border-b border-sky-500/10 bg-[#232a36] flex items-center gap-2 shrink-0 flex-wrap">
        {planetPicker}
        <span className="text-[10px] mono text-slate-500">{planet.archetype}</span>
        {buildTypeInvalid && (
          <span className="text-[9px] text-amber-300 whitespace-nowrap">
            建筑类型「{buildTypeParam}」不存在，已回退默认
          </span>
        )}
        <span className="ml-auto text-[10px] mono text-slate-400 whitespace-nowrap">
          地块 {plots.length} · 建筑 {stats.buildingCount} · 运行 {stats.activeCount}/{stats.buildingCount}
          {stats.siteCount > 0 ? ` · 在建 ${stats.siteCount}` : ''}
        </span>
      </div>

      <div className="px-2.5 py-1 bg-[#1b212b] border-b border-slate-800/80 flex flex-wrap items-center gap-1.5 text-[10px] shrink-0">
        <SearchSelect
          value={catFilter}
          onChange={(id) => setCatFilter(id as FactoryCategoryFilter)}
          options={[
            { id: 'all', label: '状态：全部' },
            { id: 'running', label: '状态：运行中' },
            { id: 'stalled', label: '状态：停产' },
            { id: 'paused', label: '状态：待机' },
            { id: 'sites', label: '状态：在建' },
            { id: 'slots', label: '状态：空槽位' },
          ]}
          placeholder="筛选状态…"
          className="w-[108px]"
        />
        <SearchSelect
          value={typeFilter}
          onChange={setTypeFilter}
          options={[
            { id: 'all', label: `类型：全部 (${stats.buildingCount})` },
            ...ownedBuildingTypes.map(([bt, cnt]) => ({
              id: bt,
              label: `${catalog.buildingName(bt)} (${cnt})`,
            })),
          ]}
          placeholder="筛选类型…"
          className="w-[136px]"
        />
        <SearchSelect
          value={sortMode}
          onChange={(id) => changeSortMode(id as FactorySortMode)}
          options={[
            { id: 'default', label: '排序：按地块分组' },
            { id: 'custom', label: '排序：自定义' },
            { id: 'tier_desc', label: '排序：等级 T↓' },
            { id: 'tier_asc', label: '排序：等级 T↑' },
            { id: 'name', label: '排序：按名称' },
          ]}
          placeholder="排序方式…"
          className="w-[132px]"
        />
        <span className="ml-auto text-[9.5px] mono text-slate-500">
          回合 {world.tick} · {planet.population > 0 ? `人口 ${Math.round(planet.population).toLocaleString()}` : '无人'}
        </span>
      </div>

      {((state?.player_snapshot?.company.land_tax_per_tick ?? 0) > 0 ||
        (state?.player_snapshot?.company.tax_alerts?.length ?? 0) > 0) && (
        <div className="px-2.5 py-1 bg-amber-500/10 border-b border-amber-500/25 text-[10px] mono flex flex-col gap-0.5 shrink-0">
          {(state?.player_snapshot?.company.land_tax_per_tick ?? 0) > 0 && (
            <div className="text-amber-200">
              地税提醒：单星超过 2 块地按地价 0.02%/t 计税（当前全服合计{' '}
              {((state?.player_snapshot?.company.land_tax_per_tick ?? 0) / 10000).toFixed(2)} Cr/t，现金不足自动转贷，逾期或超额将征收地块）
            </div>
          )}
          {(state?.player_snapshot?.company.tax_alerts ?? []).slice(-2).map((msg, i) => (
            <div key={i} className="text-rose-300">
              {msg}
            </div>
          ))}
        </div>
      )}

      <div className="flex-1 min-h-0 overflow-y-auto p-2 space-y-2">
        {plots.length === 0 ? (
          <div className="metric-card text-center py-6 text-slate-500 text-[11px] space-y-2">
            <div>当前公司在该星球尚未拥有地块，请先购买工业用地。</div>
            <button
              onClick={() => openTemp('land', { planetId: planet.id })}
              className="cta-blue text-[10px] py-0.5 px-2.5"
            >
              前往地块浏览购地
            </button>
          </div>
        ) : sortMode === 'default' ? (
          <>
            {rows.some((r) => r.kind === 'building' && pinnedSet.has(r.building.id)) && (
              <div className="border border-amber-500/35 bg-[#19202a] rounded-sm overflow-hidden">
                <div className="px-2.5 py-1 bg-amber-500/10 border-b border-amber-500/20 flex items-center gap-1.5 text-[10px] text-amber-300 font-medium">
                  <Pin className="w-3 h-3" />
                  <span>置顶设施</span>
                </div>
                {rows
                  .filter((r): r is Extract<FactoryRow, { kind: 'building' }> => r.kind === 'building' && pinnedSet.has(r.building.id))
                  .map((r) => renderBuilding(r.plot, r.building, false))}
              </div>
            )}
            {plots.map((plot) => {
              const pBuildings = (buildingsByPlot.get(plot.id) ?? []).filter((b) => {
                if (catFilter === 'sites' || catFilter === 'slots') return false;
                if (typeFilter !== 'all' && b.building_type !== typeFilter) return false;
                if (catFilter === 'running' && (!b.active || isBuildingStalled(b))) return false;
                if (catFilter === 'stalled' && !isBuildingStalled(b)) return false;
                if (catFilter === 'paused' && b.active) return false;
                return true;
              });
              const pSites = typeFilter === 'all' && (catFilter === 'all' || catFilter === 'sites') ? (sitesByPlot.get(plot.id) ?? []) : [];
              const showSlot = typeFilter === 'all' && (catFilter === 'all' || catFilter === 'slots') && plot.used_slots < plot.capacity;
              if (pBuildings.length === 0 && pSites.length === 0 && !showSlot) return null;
              return (
                <div key={plot.id} className="border border-slate-700/70 bg-[#181e27] rounded-sm overflow-hidden">
                  <div className="px-2.5 py-1 bg-[#222936] flex items-center justify-between gap-2 text-[10px]">
                    <span className="font-medium text-slate-200">
                      地块 #{plot.id} · <span className="text-sky-300">{plot.terrain_name}</span>
                    </span>
                    <span className="mono text-slate-400">
                      槽位 {plot.used_slots}/{plot.capacity}
                    </span>
                  </div>
                  {pBuildings.map((b) => renderBuilding(plot, b, true))}
                  {pSites.map((s) => renderSite(plot, s, true))}
                  {showSlot && renderSlot(plot, true)}
                </div>
              );
            })}
          </>
        ) : (
          rows.map((row) =>
            row.kind === 'building'
              ? renderBuilding(row.plot, row.building, false)
              : row.kind === 'site'
                ? renderSite(row.plot, row.site, false)
                : renderSlot(row.plot, false),
          )
        )}
      </div>
    </div>
  );
};
