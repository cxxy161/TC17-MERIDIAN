import React, { useCallback, useEffect, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { accountApi } from '../api/client';
import type { PaneProps } from '../layout/paneRegistry';
import { useSessionStore } from '../store/useSessionStore';

interface BuildingTypeStats {
  total: number;
  running: number;
  stalled: number;
  paused: number;
}

interface PlanetFulfillmentRow {
  planet_id: string;
  name: string;
  wealth_tier: number;
  population: number;
  treasury: number;
  waste_backlog: number;
  demand_qty: number;
  bought_qty: number;
  fulfillment_pct: number;
}

interface AdminOverviewData {
  tick: number;
  cpi: number;
  paused: boolean;
  tick_ms: number;
  conservation_error: number;
  runtime?: {
    uptime_secs?: number;
    tps?: number;
    tick_avg_ms?: number;
    tick_p95_ms?: number;
    users_total?: number;
    active_sessions?: number;
    ws_total?: number;
  };
  supply_chain?: {
    player_count?: number;
    npc_count?: number;
    player_net_liquid?: number;
    npc_net_liquid?: number;
    owned_plots?: number;
    total_developable_plots?: number;
    total_unclaimed_plots?: number;
    total_listed_plots?: number;
    missing_inputs_top?: Array<{ item_id: string; idle_count: number }>;
  };
  global_metrics?: {
    operating_rate_pct: number;
    stall_rate_pct: number;
    running_buildings: number;
    stalled_buildings: number;
    paused_buildings: number;
    total_buildings: number;
    buildings_by_type: Record<string, BuildingTypeStats>;
    demand_fulfillment_pct: number;
    total_city_demand_qty: number;
    total_city_bought_qty: number;
    total_population: number;
    planet_fulfillment: PlanetFulfillmentRow[];
    total_ships: number;
    busy_ships: number;
    ship_utilization_pct: number;
    ships_by_size: { small: number; medium: number; large: number };
    in_flight_count: number;
    total_bid_orders: number;
    total_ask_orders: number;
    total_open_orders: number;
    total_cash: number;
    total_savings: number;
    total_debt: number;
    total_treasuries: number;
    total_bank_reserves: number;
  };
}

export const AdminPanel: React.FC<PaneProps> = () => {
  const role = useSessionStore((s) => s.user?.role);
  const [data, setData] = useState<AdminOverviewData | null>(null);
  const [loading, setLoading] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [autoRefresh, setAutoRefresh] = useState(true);

  const fetchOverview = useCallback(async () => {
    setLoading(true);
    setErr(null);
    try {
      const res = await accountApi.adminOverview<AdminOverviewData>();
      setData(res);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (role !== 'admin') return;
    void fetchOverview();
  }, [role, fetchOverview]);

  useEffect(() => {
    if (role !== 'admin' || !autoRefresh) return;
    const id = window.setInterval(() => {
      void fetchOverview();
    }, 3000);
    return () => window.clearInterval(id);
  }, [role, autoRefresh, fetchOverview]);

  if (role !== 'admin') {
    return (
      <div className="p-4 text-xs text-rose-400 mono">
        仅管理员账号可访问全局后台遥测。
      </div>
    );
  }

  const gm = data?.global_metrics;
  const sc = data?.supply_chain;
  const rt = data?.runtime;

  return (
    <div className="h-full flex flex-col bg-[#1b212b] text-slate-200 overflow-hidden">
      <div className="px-3 py-2 border-b border-sky-500/15 bg-[#232a36] flex items-center justify-between gap-2 shrink-0 flex-wrap">
        <div className="flex items-center gap-2">
          <span className="text-[11px] font-semibold tracking-wider text-sky-300">
            管理员全局遥测
          </span>
          {data && (
            <span className="mono text-[10px] text-slate-400">
              Tick {data.tick} · CPI {data.cpi.toFixed(3)} · TPS {(rt?.tps ?? 0).toFixed(1)} · 耗时{' '}
              {(rt?.tick_avg_ms ?? 0).toFixed(1)} ms
            </span>
          )}
        </div>
        <div className="flex items-center gap-2">
          <button
            onClick={() => setAutoRefresh((v) => !v)}
            className={`pill-btn py-0 text-[10px] ${autoRefresh ? 'active' : ''}`}
          >
            {autoRefresh ? '自动刷新 3s' : '手动刷新'}
          </button>
          <button
            onClick={() => void fetchOverview()}
            disabled={loading}
            className="pill-btn py-0 text-[10px] inline-flex items-center gap-1"
          >
            <RefreshCw size={10} className={loading ? 'animate-spin' : ''} />
            刷新
          </button>
        </div>
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-3 text-xs">
        {err && <div className="p-2 border border-rose-500/40 bg-rose-950/30 text-rose-300">{err}</div>}
        {!data && !err && <div className="text-slate-500 mono">正在加载后台全局数据…</div>}

        {data && gm && (
          <>
            {/* Top Global KPI Grid */}
            <div className="grid grid-cols-2 md:grid-cols-4 gap-2">
              <div className="p-2.5 bg-[#232a36]/80 border border-slate-700/70 rounded-[2px]">
                <div className="text-[10px] text-slate-400">全局工厂停工率 / 运转率</div>
                <div className="mt-1 mono text-base font-semibold">
                  <span className={gm.stall_rate_pct > 50 ? 'text-amber-300' : 'text-emerald-300'}>
                    {gm.stall_rate_pct.toFixed(1)}%
                  </span>
                  <span className="text-slate-500 mx-1">/</span>
                  <span className="text-sky-300">{gm.operating_rate_pct.toFixed(1)}%</span>
                </div>
                <div className="mt-1 mono text-[10px] text-slate-400">
                  转 {gm.running_buildings} · 停 {gm.stalled_buildings} · 关 {gm.paused_buildings}（共 {gm.total_buildings}）
                </div>
              </div>

              <div className="p-2.5 bg-[#232a36]/80 border border-slate-700/70 rounded-[2px]">
                <div className="text-[10px] text-slate-400">全星系城市需求满足率</div>
                <div className="mt-1 mono text-base font-semibold text-emerald-300">
                  {gm.demand_fulfillment_pct.toFixed(1)}%
                </div>
                <div className="mt-1 mono text-[10px] text-slate-400">
                  实购 {gm.total_city_bought_qty.toLocaleString()} / 需求 {gm.total_city_demand_qty.toLocaleString()} · 人口{' '}
                  {Math.round(gm.total_population).toLocaleString()}
                </div>
              </div>

              <div className="p-2.5 bg-[#232a36]/80 border border-slate-700/70 rounded-[2px]">
                <div className="text-[10px] text-slate-400">全星系舰队与运力</div>
                <div className="mt-1 mono text-base font-semibold text-sky-300">
                  {gm.total_ships} 艘
                  <span className="text-[11px] text-slate-400 ml-1.5">
                    (在途 {gm.busy_ships} / {gm.ship_utilization_pct.toFixed(0)}%)
                  </span>
                </div>
                <div className="mt-1 mono text-[10px] text-slate-400">
                  小 {gm.ships_by_size.small} · 中 {gm.ships_by_size.medium} · 大 {gm.ships_by_size.large}
                </div>
              </div>

              <div className="p-2.5 bg-[#232a36]/80 border border-slate-700/70 rounded-[2px]">
                <div className="text-[10px] text-slate-400">公司、挂单与守恒校验</div>
                <div className="mt-1 mono text-base font-semibold text-slate-100">
                  {(sc?.player_count ?? 0) + (sc?.npc_count ?? 0)} 家
                  <span className="text-[11px] text-slate-400 ml-1.5">
                    (玩家 {sc?.player_count ?? 0} / NPC {sc?.npc_count ?? 0})
                  </span>
                </div>
                <div className="mt-1 mono text-[10px] text-slate-400">
                  挂单 {gm.total_open_orders} (买{gm.total_bid_orders}/卖{gm.total_ask_orders}) · 守恒误差{' '}
                  <span className={data.conservation_error === 0 ? 'text-emerald-400' : 'text-rose-400'}>
                    {data.conservation_error}
                  </span>
                </div>
              </div>
            </div>

            {/* Financial & Land Strip */}
            <div className="grid grid-cols-2 md:grid-cols-5 gap-2 mono text-[11px] p-2 bg-[#181e26] border border-slate-800 rounded-[2px]">
              <div>全服现金: <b className="text-emerald-300">{Math.round(gm.total_cash).toLocaleString()}</b></div>
              <div>全服储蓄: <b className="text-sky-300">{Math.round(gm.total_savings).toLocaleString()}</b></div>
              <div>全服负债: <b className="text-amber-300">{Math.round(gm.total_debt).toLocaleString()}</b></div>
              <div>市政总金库: <b className="text-purple-300">{Math.round(gm.total_treasuries).toLocaleString()}</b></div>
              <div>
                地块: <b className="text-slate-100">{sc?.owned_plots ?? 0}</b> 已占 /{' '}
                <b className="text-slate-300">{sc?.total_unclaimed_plots ?? 0}</b> 未认领 /{' '}
                <b className="text-amber-300">{sc?.total_listed_plots ?? 0}</b> 挂牌
              </div>
            </div>

            {/* Planet Fulfillment Table */}
            <div className="border border-slate-800 rounded-[2px] overflow-hidden">
              <div className="px-2.5 py-1.5 bg-[#232a36] text-[11px] font-semibold text-slate-300 border-b border-slate-800">
                各行星城市满足率与市政状态
              </div>
              <table className="w-full text-[11px] mono">
                <thead className="bg-[#181e26] text-slate-400">
                  <tr>
                    <th className="text-left px-2.5 py-1 font-normal">行星</th>
                    <th className="text-right px-2 py-1 font-normal">等级</th>
                    <th className="text-right px-2 py-1 font-normal">人口</th>
                    <th className="text-right px-2 py-1 font-normal">满足率</th>
                    <th className="text-right px-2 py-1 font-normal">实购 / 需求</th>
                    <th className="text-right px-2 py-1 font-normal">市政金库</th>
                    <th className="text-right px-2.5 py-1 font-normal">待消纳垃圾</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-800/70">
                  {gm.planet_fulfillment.map((pf) => (
                    <tr key={pf.planet_id} className="hover:bg-sky-500/5">
                      <td className="px-2.5 py-1 text-slate-200">{pf.name} ({pf.planet_id})</td>
                      <td className="px-2 py-1 text-right text-sky-300">T{pf.wealth_tier}</td>
                      <td className="px-2 py-1 text-right text-slate-300">{Math.round(pf.population).toLocaleString()}</td>
                      <td className="px-2 py-1 text-right">
                        <span className={pf.fulfillment_pct >= 60 ? 'text-emerald-300' : pf.fulfillment_pct >= 25 ? 'text-amber-300' : 'text-rose-300'}>
                          {pf.fulfillment_pct.toFixed(1)}%
                        </span>
                      </td>
                      <td className="px-2 py-1 text-right text-slate-300">{pf.bought_qty} / {pf.demand_qty}</td>
                      <td className="px-2 py-1 text-right text-purple-300">{Math.round(pf.treasury).toLocaleString()}</td>
                      <td className="px-2.5 py-1 text-right text-slate-400">{pf.waste_backlog.toLocaleString()}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            {/* Buildings by Type + Top Missing Inputs */}
            <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
              <div className="border border-slate-800 rounded-[2px] overflow-hidden">
                <div className="px-2.5 py-1.5 bg-[#232a36] text-[11px] font-semibold text-slate-300 border-b border-slate-800">
                  各类型工厂运转与停工分布
                </div>
                <table className="w-full text-[11px] mono">
                  <thead className="bg-[#181e26] text-slate-400">
                    <tr>
                      <th className="text-left px-2.5 py-1 font-normal">建筑类型</th>
                      <th className="text-right px-2 py-1 font-normal">总数</th>
                      <th className="text-right px-2 py-1 font-normal">运转</th>
                      <th className="text-right px-2 py-1 font-normal">停机</th>
                      <th className="text-right px-2.5 py-1 font-normal">关停</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-800/70">
                    {Object.entries(gm.buildings_by_type).map(([bt, st]) => (
                      <tr key={bt}>
                        <td className="px-2.5 py-1 text-slate-200">{bt}</td>
                        <td className="px-2 py-1 text-right text-slate-300">{st.total}</td>
                        <td className="px-2 py-1 text-right text-emerald-300">{st.running}</td>
                        <td className="px-2 py-1 text-right text-amber-300">{st.stalled}</td>
                        <td className="px-2.5 py-1 text-right text-rose-300">{st.paused}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>

              <div className="border border-slate-800 rounded-[2px] overflow-hidden">
                <div className="px-2.5 py-1.5 bg-[#232a36] text-[11px] font-semibold text-slate-300 border-b border-slate-800">
                  全局缺料停机 Top 10 瓶颈
                </div>
                <div className="p-2.5 space-y-1.5 mono text-[11px]">
                  {(sc?.missing_inputs_top ?? []).length === 0 ? (
                    <div className="text-slate-500">暂无明显缺料瓶颈</div>
                  ) : (
                    (sc?.missing_inputs_top ?? []).map((row) => (
                      <div key={row.item_id} className="flex items-center justify-between">
                        <span className="text-slate-200">{row.item_id}</span>
                        <span className="text-amber-300">{row.idle_count} 座停机</span>
                      </div>
                    ))
                  )}
                </div>
              </div>
            </div>
          </>
        )}
      </div>
    </div>
  );
};
