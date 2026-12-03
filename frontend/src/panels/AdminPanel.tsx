import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { RefreshCw, Pause, Play, SkipForward, RotateCcw, Coins, ShieldAlert, ArrowUpDown } from 'lucide-react';
import { accountApi, api } from '../api/client';
import type { PaneProps } from '../layout/paneRegistry';
import { SearchSelect } from '../components/SearchSelect';
import { useCatalogIndex } from '../entities/hooks';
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

interface AdminOpenOrder {
  order_id: number;
  station_id: string;
  item_id: string;
  side: 'buy' | 'sell';
  price: number;
  qty: number;
  remaining_qty: number;
}

interface AdminCompanyRow {
  id: string;
  name: string;
  is_player: boolean;
  profession: string;
  home_planet_id: string;
  cash: number;
  savings: number;
  debt: number;
  net_liquid: number;
  estimated_assets?: number;
  cash_growth_50t?: number;
  assets_growth_50t?: number;
  cash_growth_pct_50t?: number;
  assets_growth_pct_50t?: number;
  growth_window_ticks?: number;
  distress_ticks: number;
  plots_count: number;
  plots?: Array<{
    id: number;
    planet_id: string;
    slot_id: number;
    terrain_name: string;
    used_slots: number;
    capacity: number;
    buildings_count: number;
  }>;
  open_orders_count: number;
  open_orders?: AdminOpenOrder[];
  buildings?: Array<{
    id: number;
    planet_id: string;
    building_type: string;
    recipe_id: string;
    active: boolean;
    active_batch: boolean;
    progress: number;
    idle_ticks: number;
    efficiency: number;
    stall_reason?: string | null;
  }>;
  ships?: Array<{
    id: number;
    size: string;
    capacity: number;
    location: string;
    durability: number;
    busy_until: number;
    is_busy: boolean;
    fuel: number;
    fuel_capacity: number;
  }>;
  ground_inv?: Record<string, Record<string, number>>;
  station_inv?: Record<string, Record<string, number>>;
  player_script?: {
    enabled: boolean;
    modules_count: number;
    memory_bytes: number;
    logs_count: number;
    cpu_used_ms: number;
    error?: string | null;
  } | null;
}

interface AdminPlanetRow {
  id: string;
  system_id: string;
  name: string;
  archetype: string;
  habitability: number;
  city_count: number;
  population: number;
  wealth_tier: number;
  prosperity: number;
  treasury: number;
  bank_reserves: number;
  bank_deposits: number;
  bank_loans: number;
  waste_backlog: number;
  unclaimed_plots: number;
  primary_land_price: number;
}

interface AdminAccountRow {
  id: number;
  email: string;
  nickname: string;
  role: string;
  status: string;
  company_id: string;
  company_name: string;
  net_liquid: number;
  script_enabled: boolean;
  active_sessions: number;
  ws_connections: number;
}

interface AdminOverviewData {
  tick: number;
  cpi: number;
  paused: boolean;
  tick_ms: number;
  headless_fast?: boolean;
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
  companies?: AdminCompanyRow[];
  planets?: AdminPlanetRow[];
  accounts?: AdminAccountRow[];
  in_flight?: Array<{
    ship_id: number;
    owner_id: string;
    from: string;
    to: string;
    arrival_tick: number;
    cargo?: Record<string, number>;
  }>;
  recent_trades?: Array<{
    tick: number;
    station_id: string;
    item_id: string;
    qty: number;
    price: number;
    buyer_id: string;
    seller_id: string;
  }>;
  sys_logs?: Array<{ tick?: number; level?: string; message?: string }>;
}

type AdminTab = 'overview' | 'companies' | 'planets' | 'accounts' | 'sim';

const fmt = (n: number | undefined, digits = 0) =>
  typeof n === 'number' && Number.isFinite(n)
    ? n.toLocaleString('en-US', { maximumFractionDigits: digits, minimumFractionDigits: digits })
    : '—';

export const AdminPanel: React.FC<PaneProps> = () => {
  const user = useSessionStore((s) => s.user);
  const catalog = useCatalogIndex();
  const [tab, setTab] = useState<AdminTab>('overview');
  const [data, setData] = useState<AdminOverviewData | null>(null);
  const [loading, setLoading] = useState(false);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [actionMsg, setActionMsg] = useState<string | null>(null);

  // Company & Orders tab state
  const [compFilter, setCompFilter] = useState<'all' | 'player' | 'npc'>('all');
  const [compQuery, setCompQuery] = useState('');
  const [compSortKey, setCompSortKey] = useState<
    | 'estimated_assets'
    | 'net_liquid'
    | 'cash'
    | 'debt'
    | 'assets_growth_50t'
    | 'cash_growth_50t'
    | 'plots_count'
    | 'buildings_count'
    | 'ships_count'
    | 'open_orders_count'
  >('estimated_assets');
  const [compSortDir, setCompSortDir] = useState<'desc' | 'asc'>('desc');
  const [selectedCompId, setSelectedCompId] = useState<string | null>(null);
  const [grantAmount, setGrantAmount] = useState('10000');

  // Sandbox inspector state
  const [sandboxView, setSandboxView] = useState<{
    companyId: string;
    payload: unknown;
  } | null>(null);

  // Sim control state
  const [tickMsInput, setTickMsInput] = useState('1000');
  const [confirmReset, setConfirmReset] = useState(false);

  const load = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    setError(null);
    try {
      const resp = await accountApi.adminOverview<AdminOverviewData>();
      setData(resp);
      if (!silent && resp.tick_ms) {
        setTickMsInput(String(resp.tick_ms));
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (user?.role === 'admin') {
      void load(false);
    }
  }, [user?.role, load]);

  useEffect(() => {
    if (user?.role !== 'admin' || !autoRefresh) return;
    let busy = false;
    const timer = window.setInterval(() => {
      if (busy) return;
      busy = true;
      void load(true).finally(() => {
        busy = false;
      });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [user?.role, autoRefresh, load]);

  const companies = useMemo(() => data?.companies ?? [], [data?.companies]);
  const filteredCompanies = useMemo(() => {
    const q = compQuery.trim().toLowerCase();
    const list = companies.filter((c) => {
      if (compFilter === 'player' && !c.is_player) return false;
      if (compFilter === 'npc' && c.is_player) return false;
      if (!q) return true;
      return c.id.toLowerCase().includes(q) || c.name.toLowerCase().includes(q);
    });
    const metricOf = (c: AdminCompanyRow): number => {
      switch (compSortKey) {
        case 'estimated_assets':
          return c.estimated_assets ?? c.net_liquid;
        case 'net_liquid':
          return c.net_liquid;
        case 'cash':
          return c.cash;
        case 'debt':
          return c.debt;
        case 'assets_growth_50t':
          return c.assets_growth_50t ?? 0;
        case 'cash_growth_50t':
          return c.cash_growth_50t ?? 0;
        case 'plots_count':
          return c.plots_count ?? 0;
        case 'buildings_count':
          return c.buildings?.length ?? 0;
        case 'ships_count':
          return c.ships?.length ?? 0;
        case 'open_orders_count':
          return c.open_orders_count ?? 0;
      }
    };
    const dir = compSortDir === 'desc' ? -1 : 1;
    return [...list].sort((a, b) => {
      const diff = metricOf(a) - metricOf(b);
      if (Math.abs(diff) > 1e-9) return diff * dir;
      return a.id.localeCompare(b.id);
    });
  }, [companies, compFilter, compQuery, compSortKey, compSortDir]);

  const selectedCompany = useMemo(() => {
    if (selectedCompId) {
      const found = companies.find((c) => c.id === selectedCompId);
      if (found) return found;
    }
    return filteredCompanies[0] ?? companies[0] ?? null;
  }, [companies, filteredCompanies, selectedCompId]);

  if (user?.role !== 'admin') {
    return (
      <div className="p-4 text-xs text-slate-400">
        仅管理员账号可访问管理后台。
      </div>
    );
  }

  const gm = data?.global_metrics;
  const sc = data?.supply_chain;
  const rt = data?.runtime;

  const handleGrantCash = async () => {
    if (!selectedCompany) return;
    const amt = Number(grantAmount);
    if (!Number.isFinite(amt) || amt <= 0) {
      setError('请输入大于 0 的发钱金额');
      return;
    }
    try {
      const res = await accountApi.adminGrantCash(selectedCompany.id, amt);
      setActionMsg(`已向 ${selectedCompany.name} (${selectedCompany.id}) 发放 +${fmt(amt, 2)} Cr，当前现金 ${fmt(res.cash, 2)} Cr`);
      void load(true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleSimControl = async (action: 'pause' | 'resume' | 'step' | 'speed' | 'reset') => {
    try {
      const tickMs = action === 'speed' ? Number(tickMsInput) : undefined;
      await api.simControl(action, tickMs);
      setConfirmReset(false);
      setActionMsg(`仿真控制已执行：${action}`);
      void load(true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div className="h-full flex flex-col text-[11px] text-slate-200 overflow-hidden">
      {/* Header */}
      <div className="px-3 py-2 border-b border-slate-800 flex items-center justify-between gap-2 shrink-0 bg-[#191f28]">
        <div className="flex items-center gap-3 flex-wrap">
          <span className="font-semibold text-slate-100">管理后台</span>
          {data && (
            <span className="mono text-[10px] text-slate-400">
              Tick #{data.tick} · CPI {data.cpi.toFixed(3)} ·{' '}
              {data.paused
                ? '已暂停'
                : data.headless_fast
                  ? '去前端最快'
                  : data.tick_ms === 0
                    ? '最快 (0ms)'
                    : `${data.tick_ms}ms/t`}
            </span>
          )}
          <div className="flex items-center gap-1 ml-1">
            {([
              ['overview', '总览'],
              ['companies', '公司与挂单'],
              ['planets', '行星与市场'],
              ['accounts', '账号与脚本'],
              ['sim', '仿真与日志'],
            ] as Array<[AdminTab, string]>).map(([id, label]) => (
              <button
                key={id}
                onClick={() => setTab(id)}
                className={`px-2 py-0.5 rounded-sm text-[10px] border transition ${
                  tab === id
                    ? 'bg-sky-500/20 border-sky-400/50 text-sky-200'
                    : 'bg-[#1f2632] border-slate-700/70 text-slate-400 hover:text-slate-200'
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
        <div className="flex items-center gap-2 shrink-0">
          <label className="flex items-center gap-1 text-[10px] text-slate-400 cursor-pointer select-none">
            <input
              type="checkbox"
              checked={autoRefresh}
              onChange={(e) => setAutoRefresh(e.target.checked)}
              className="accent-sky-400"
            />
            自动刷新(1s)
          </label>
          <button
            onClick={() => void load(false)}
            disabled={loading}
            className="pill-btn flex items-center gap-1 text-[10px]"
          >
            <RefreshCw className={`w-3 h-3 ${loading ? 'animate-spin' : ''}`} />
            刷新
          </button>
        </div>
      </div>

      {error && (
        <div className="mx-3 mt-2 p-2 rounded border border-rose-500/40 bg-rose-950/30 text-rose-200 flex justify-between items-center shrink-0">
          <span>加载/操作失败：{error}</span>
          <button onClick={() => setError(null)} className="text-[10px] underline">关闭</button>
        </div>
      )}
      {actionMsg && (
        <div className="mx-3 mt-2 p-2 rounded border border-emerald-500/40 bg-emerald-950/30 text-emerald-200 flex justify-between items-center shrink-0">
          <span>{actionMsg}</span>
          <button onClick={() => setActionMsg(null)} className="text-[10px] underline">关闭</button>
        </div>
      )}

      {/* Body */}
      <div className="flex-1 overflow-auto p-3 space-y-3">
        {tab === 'overview' && (
          <>
            <div className="grid grid-cols-2 lg:grid-cols-4 gap-2">
              <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                <div className="text-[10px] text-slate-400">运行健康</div>
                <div className="mt-1 space-y-0.5 mono text-[10px]">
                  <div>TPS: <span className="text-slate-100">{fmt(rt?.tps, 2)}</span> · P95: <span className="text-slate-100">{fmt(rt?.tick_p95_ms, 1)}ms</span></div>
                  <div>在线WS: <span className="text-slate-100">{rt?.ws_total ?? 0}</span> · 会话: <span className="text-slate-100">{rt?.active_sessions ?? 0}</span></div>
                  <div>玩家/NPC: <span className="text-slate-100">{sc?.player_count ?? 0} / {sc?.npc_count ?? 0}</span></div>
                </div>
              </div>

              <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                <div className="text-[10px] text-slate-400">全服资金与银行</div>
                <div className="mt-1 space-y-0.5 mono text-[10px]">
                  <div>公司现金: <span className="text-emerald-300">{fmt(gm?.total_cash, 0)} Cr</span></div>
                  <div>存款/贷款: <span className="text-slate-100">{fmt(gm?.total_savings, 0)} / {fmt(gm?.total_debt, 0)}</span></div>
                  <div>国库/储备: <span className="text-slate-100">{fmt(gm?.total_treasuries, 0)} / {fmt(gm?.total_bank_reserves, 0)}</span></div>
                </div>
              </div>

              <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                <div className="text-[10px] text-slate-400">全服飞船与挂单</div>
                <div className="mt-1 space-y-0.5 mono text-[10px]">
                  <div>飞船总数: <span className="text-slate-100">{gm?.total_ships ?? 0}</span>（忙碌 {gm?.busy_ships ?? 0} · {fmt(gm?.ship_utilization_pct, 1)}%）</div>
                  <div>小/中/大: <span className="text-slate-100">{gm?.ships_by_size.small ?? 0} / {gm?.ships_by_size.medium ?? 0} / {gm?.ships_by_size.large ?? 0}</span></div>
                  <div>全服挂单: <span className="text-slate-100">{gm?.total_open_orders ?? 0}</span>（买 {gm?.total_bid_orders ?? 0} / 卖 {gm?.total_ask_orders ?? 0}）</div>
                </div>
              </div>

              <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                <div className="text-[10px] text-slate-400">全服供需与开机率</div>
                <div className="mt-1 space-y-0.5 mono text-[10px]">
                  <div>开机率: <span className="text-emerald-300">{fmt(gm?.operating_rate_pct, 1)}%</span>（停产 {fmt(gm?.stall_rate_pct, 1)}%）</div>
                  <div>城市满足率: <span className="text-sky-300">{fmt(gm?.demand_fulfillment_pct, 1)}%</span>（{fmt(gm?.total_city_bought_qty)}/{fmt(gm?.total_city_demand_qty)}）</div>
                  <div>守恒误差: <span className="text-slate-100">{fmt(data?.conservation_error, 4)}</span></div>
                </div>
              </div>
            </div>

            {gm && (
              <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                <div className="text-[11px] font-medium text-slate-200 mb-2">
                  全服设施分类汇总（运行 {gm.running_buildings} / 停产 {gm.stalled_buildings} / 待机 {gm.paused_buildings} / 总计 {gm.total_buildings}）
                </div>
                <div className="overflow-x-auto">
                  <table className="w-full text-left border-collapse mono text-[10px]">
                    <thead>
                      <tr className="border-b border-slate-800 text-slate-400">
                        <th className="py-1 pr-3">设施类型</th>
                        <th className="py-1 pr-3 text-right">总数</th>
                        <th className="py-1 pr-3 text-right text-emerald-400">运行中</th>
                        <th className="py-1 pr-3 text-right text-amber-400">缺料停产</th>
                        <th className="py-1 text-right text-slate-400">手动待机</th>
                      </tr>
                    </thead>
                    <tbody>
                      {Object.entries(gm.buildings_by_type).map(([bt, st]) => (
                        <tr key={bt} className="border-b border-slate-800/50">
                          <td className="py-1 pr-3 text-slate-200">{catalog.buildingName(bt)} <span className="text-slate-500">({bt})</span></td>
                          <td className="py-1 pr-3 text-right">{st.total}</td>
                          <td className="py-1 pr-3 text-right text-emerald-300">{st.running}</td>
                          <td className="py-1 pr-3 text-right text-amber-300">{st.stalled}</td>
                          <td className="py-1 text-right text-slate-400">{st.paused}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            )}

            {gm && (
              <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                <div className="text-[11px] font-medium text-slate-200 mb-2">行星城市供需履约明细</div>
                <div className="overflow-x-auto">
                  <table className="w-full text-left border-collapse mono text-[10px]">
                    <thead>
                      <tr className="border-b border-slate-800 text-slate-400">
                        <th className="py-1 pr-3">行星</th>
                        <th className="py-1 pr-3 text-right">等级</th>
                        <th className="py-1 pr-3 text-right">人口</th>
                        <th className="py-1 pr-3 text-right">需求</th>
                        <th className="py-1 pr-3 text-right">已购</th>
                        <th className="py-1 pr-3 text-right">满足率</th>
                        <th className="py-1 pr-3 text-right">国库 Cr</th>
                        <th className="py-1 text-right">垃圾堆积</th>
                      </tr>
                    </thead>
                    <tbody>
                      {gm.planet_fulfillment.map((row) => (
                        <tr key={row.planet_id} className="border-b border-slate-800/50">
                          <td className="py-1 pr-3 text-slate-200">{row.name} ({row.planet_id})</td>
                          <td className="py-1 pr-3 text-right">T{row.wealth_tier}</td>
                          <td className="py-1 pr-3 text-right">{fmt(row.population)}</td>
                          <td className="py-1 pr-3 text-right">{fmt(row.demand_qty)}</td>
                          <td className="py-1 pr-3 text-right">{fmt(row.bought_qty)}</td>
                          <td className="py-1 pr-3 text-right text-sky-300">{fmt(row.fulfillment_pct, 1)}%</td>
                          <td className="py-1 pr-3 text-right text-emerald-300">{fmt(row.treasury, 0)}</td>
                          <td className="py-1 text-right">{fmt(row.waste_backlog)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            )}
          </>
        )}

        {tab === 'companies' && (
          <div className="grid grid-cols-1 lg:grid-cols-[280px_1fr] gap-3 h-full min-h-[420px]">
            {/* Left Company List */}
            <div className="border border-slate-800 rounded bg-[#1a2029] flex flex-col overflow-hidden">
              <div className="p-2 border-b border-slate-800 space-y-1.5">
                <input
                  value={compQuery}
                  onChange={(e) => setCompQuery(e.target.value)}
                  placeholder="搜索公司 ID / 名称..."
                  className="w-full bg-[#13171f] border border-slate-700 rounded-sm px-2 py-1 text-[10px]"
                />
                <div className="flex gap-1 text-[10px]">
                  {([
                    ['all', `全部 (${companies.length})`],
                    ['player', '玩家'],
                    ['npc', 'NPC'],
                  ] as const).map(([k, lbl]) => (
                    <button
                      key={k}
                      onClick={() => setCompFilter(k)}
                      className={`flex-1 py-0.5 rounded-sm border ${
                        compFilter === k
                          ? 'bg-sky-500/20 border-sky-400/50 text-sky-200'
                          : 'border-slate-700 text-slate-400'
                      }`}
                    >
                      {lbl}
                    </button>
                  ))}
                </div>
                <div className="flex items-center gap-1 text-[10px]">
                  <SearchSelect
                    value={compSortKey}
                    onChange={(id) => setCompSortKey(id as typeof compSortKey)}
                    options={[
                      { id: 'estimated_assets', label: '排序：总资产预估' },
                      { id: 'assets_growth_50t', label: '排序：50t 资产增速' },
                      { id: 'cash_growth_50t', label: '排序：50t 资金增速' },
                      { id: 'net_liquid', label: '排序：净流动资金' },
                      { id: 'cash', label: '排序：可用现金' },
                      { id: 'debt', label: '排序：银行贷款' },
                      { id: 'plots_count', label: '排序：地块数' },
                      { id: 'buildings_count', label: '排序：建筑数' },
                      { id: 'ships_count', label: '排序：飞船数' },
                      { id: 'open_orders_count', label: '排序：挂单数' },
                    ]}
                    placeholder="排序方式…"
                    className="flex-1 min-w-0"
                  />
                  <button
                    type="button"
                    onClick={() => setCompSortDir((d) => (d === 'desc' ? 'asc' : 'desc'))}
                    title={compSortDir === 'desc' ? '当前降序，点击切换升序' : '当前升序，点击切换降序'}
                    className="px-1.5 py-0.5 border border-slate-700 bg-[#13171f] hover:border-sky-400/50 rounded-sm text-slate-300 flex items-center gap-0.5 shrink-0"
                  >
                    <ArrowUpDown className="w-3 h-3" />
                    <span>{compSortDir === 'desc' ? '降' : '升'}</span>
                  </button>
                </div>
              </div>
              <div className="flex-1 overflow-auto divide-y divide-slate-800/60">
                {filteredCompanies.map((c) => {
                  const estAssets = c.estimated_assets ?? c.net_liquid;
                  const ag50 = c.assets_growth_50t ?? 0;
                  return (
                    <button
                      key={c.id}
                      onClick={() => setSelectedCompId(c.id)}
                      className={`w-full text-left px-2.5 py-1.5 transition ${
                        selectedCompany?.id === c.id ? 'bg-sky-500/15' : 'hover:bg-slate-800/40'
                      }`}
                    >
                      <div className="flex justify-between items-center">
                        <span className="font-medium text-slate-100 truncate">
                          {c.is_player ? '👤 ' : '🤖 '}
                          {c.name}
                        </span>
                        <span className="mono text-[9px] text-slate-400">{c.id}</span>
                      </div>
                      <div className="flex justify-between mono text-[9px] text-slate-400 mt-0.5">
                        <span>资产 {fmt(estAssets, 0)} · 现 {fmt(c.cash, 0)}</span>
                        <span className={ag50 >= 0 ? 'text-emerald-400' : 'text-rose-400'}>
                          50t {ag50 >= 0 ? '+' : ''}{fmt(ag50, 0)}
                        </span>
                      </div>
                      <div className="flex justify-between mono text-[9px] text-slate-500">
                        <span>地 {c.plots_count} · 厂 {c.buildings?.length ?? 0} · 船 {c.ships?.length ?? 0}</span>
                        <span>挂单 {c.open_orders_count}</span>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>

            {/* Right Company Detail */}
            {selectedCompany ? (
              <div className="space-y-3 overflow-auto">
                <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029] flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <div className="font-semibold text-slate-100 text-xs">
                      {selectedCompany.name} <span className="mono text-slate-400">({selectedCompany.id})</span>
                      <span className="ml-2 text-[10px] px-1.5 py-0.5 rounded bg-slate-800 text-slate-300">
                        {selectedCompany.is_player ? '玩家' : 'NPC'} · {selectedCompany.home_planet_id}
                      </span>
                    </div>
                    <div className="mono text-[10px] text-slate-400 mt-1">
                      现金 <span className="text-emerald-300">{fmt(selectedCompany.cash, 2)}</span> · 存款 {fmt(selectedCompany.savings, 0)} · 贷款 {fmt(selectedCompany.debt, 0)} · 净流动 {fmt(selectedCompany.net_liquid, 0)} Cr
                    </div>
                    <div className="mono text-[10px] text-slate-400 mt-0.5 flex flex-wrap gap-x-3">
                      <span>
                        总资产预估 <strong className="text-sky-300">{fmt(selectedCompany.estimated_assets ?? selectedCompany.net_liquid, 0)}</strong> Cr
                      </span>
                      <span>
                        资金增速({selectedCompany.growth_window_ticks ?? 0}t){' '}
                        <strong className={(selectedCompany.cash_growth_50t ?? 0) >= 0 ? 'text-emerald-300' : 'text-rose-300'}>
                          {(selectedCompany.cash_growth_50t ?? 0) >= 0 ? '+' : ''}
                          {fmt(selectedCompany.cash_growth_50t ?? 0, 0)} ({(selectedCompany.cash_growth_pct_50t ?? 0) >= 0 ? '+' : ''}
                          {fmt(selectedCompany.cash_growth_pct_50t ?? 0, 2)}%)
                        </strong>
                      </span>
                      <span>
                        资产增速({selectedCompany.growth_window_ticks ?? 0}t){' '}
                        <strong className={(selectedCompany.assets_growth_50t ?? 0) >= 0 ? 'text-emerald-300' : 'text-rose-300'}>
                          {(selectedCompany.assets_growth_50t ?? 0) >= 0 ? '+' : ''}
                          {fmt(selectedCompany.assets_growth_50t ?? 0, 0)} ({(selectedCompany.assets_growth_pct_50t ?? 0) >= 0 ? '+' : ''}
                          {fmt(selectedCompany.assets_growth_pct_50t ?? 0, 2)}%)
                        </strong>
                      </span>
                    </div>
                  </div>
                  {/* Grant Cash Box */}
                  <div className="flex items-center gap-1.5">
                    <input
                      type="number"
                      min={1}
                      step={1000}
                      value={grantAmount}
                      onChange={(e) => setGrantAmount(e.target.value)}
                      className="w-24 bg-[#13171f] border border-slate-700 rounded-sm px-2 py-1 text-right mono text-[10px]"
                      placeholder="金额 Cr"
                    />
                    <button
                      onClick={() => void handleGrantCash()}
                      className="pill-btn flex items-center gap-1 text-[10px] text-amber-300 border-amber-500/50 bg-amber-500/10"
                    >
                      <Coins className="w-3 h-3" />
                      发放现金
                    </button>
                  </div>
                </div>

                {/* Open Orders Table */}
                <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                  <div className="font-medium text-slate-200 mb-1.5">
                    当前挂单明细（{selectedCompany.open_orders?.length ?? 0} 笔，实时刷新）
                  </div>
                  {(selectedCompany.open_orders?.length ?? 0) === 0 ? (
                    <div className="text-[10px] text-slate-500">当前无挂单</div>
                  ) : (
                    <div className="overflow-x-auto max-h-56 overflow-y-auto">
                      <table className="w-full text-left border-collapse mono text-[10px]">
                        <thead>
                          <tr className="border-b border-slate-800 text-slate-400">
                            <th className="py-1 pr-2">单号</th>
                            <th className="py-1 pr-2">站点</th>
                            <th className="py-1 pr-2">方向</th>
                            <th className="py-1 pr-2">物品</th>
                            <th className="py-1 pr-2 text-right">单价 Cr</th>
                            <th className="py-1 text-right">剩余 / 总量</th>
                          </tr>
                        </thead>
                        <tbody>
                          {(selectedCompany.open_orders ?? []).map((o) => (
                            <tr key={o.order_id} className="border-b border-slate-800/50">
                              <td className="py-1 pr-2 text-slate-400">#{o.order_id}</td>
                              <td className="py-1 pr-2">{o.station_id}</td>
                              <td className={`py-1 pr-2 ${o.side === 'buy' ? 'text-emerald-400' : 'text-rose-400'}`}>
                                {o.side === 'buy' ? '买入' : '卖出'}
                              </td>
                              <td className="py-1 pr-2 text-slate-200">{catalog.itemName(o.item_id)} <span className="text-slate-500">({o.item_id})</span></td>
                              <td className="py-1 pr-2 text-right">{fmt(o.price, 2)}</td>
                              <td className="py-1 text-right">{o.remaining_qty} / {o.qty}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>

                {/* Buildings */}
                <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                  <div className="font-medium text-slate-200 mb-1.5">设施列表（{selectedCompany.buildings?.length ?? 0}）</div>
                  <div className="overflow-x-auto max-h-48 overflow-y-auto">
                    <table className="w-full text-left border-collapse mono text-[10px]">
                      <thead>
                        <tr className="border-b border-slate-800 text-slate-400">
                          <th className="py-1 pr-2">ID</th>
                          <th className="py-1 pr-2">行星</th>
                          <th className="py-1 pr-2">设施</th>
                          <th className="py-1 pr-2">配方</th>
                          <th className="py-1 pr-2">状态</th>
                          <th className="py-1">停产原因</th>
                        </tr>
                      </thead>
                      <tbody>
                        {(selectedCompany.buildings ?? []).map((b) => (
                          <tr key={b.id} className="border-b border-slate-800/50">
                            <td className="py-1 pr-2">#{b.id}</td>
                            <td className="py-1 pr-2">{b.planet_id}</td>
                            <td className="py-1 pr-2">{catalog.buildingName(b.building_type)}</td>
                            <td className="py-1 pr-2">{catalog.recipeName(b.recipe_id)}</td>
                            <td className="py-1 pr-2">{!b.active ? '待机' : b.active_batch ? `运行(${b.progress})` : '缺料'}</td>
                            <td className="py-1 text-amber-300/90">{b.stall_reason ?? '—'}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>

                {/* Ships */}
                <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                  <div className="font-medium text-slate-200 mb-1.5">飞船列表（{selectedCompany.ships?.length ?? 0}）</div>
                  <div className="overflow-x-auto max-h-40 overflow-y-auto">
                    <table className="w-full text-left border-collapse mono text-[10px]">
                      <thead>
                        <tr className="border-b border-slate-800 text-slate-400">
                          <th className="py-1 pr-2">ID</th>
                          <th className="py-1 pr-2">规格</th>
                          <th className="py-1 pr-2">位置</th>
                          <th className="py-1 pr-2 text-right">耐久</th>
                          <th className="py-1 pr-2 text-right">燃料</th>
                          <th className="py-1">状态</th>
                        </tr>
                      </thead>
                      <tbody>
                        {(selectedCompany.ships ?? []).map((s) => (
                          <tr key={s.id} className="border-b border-slate-800/50">
                            <td className="py-1 pr-2">#{s.id}</td>
                            <td className="py-1 pr-2">{s.size}</td>
                            <td className="py-1 pr-2">{s.location}</td>
                            <td className="py-1 pr-2 text-right">{s.durability.toFixed(0)}%</td>
                            <td className="py-1 pr-2 text-right">{s.fuel}/{s.fuel_capacity}</td>
                            <td className="py-1">{s.is_busy ? `航行至 T#${s.busy_until}` : '空闲'}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>

                {/* Plots */}
                <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                  <div className="font-medium text-slate-200 mb-1.5">
                    名下地块（{selectedCompany.plots?.length ?? selectedCompany.plots_count}）
                  </div>
                  {(selectedCompany.plots?.length ?? 0) === 0 ? (
                    <div className="text-[10px] text-slate-500">暂无地块</div>
                  ) : (
                    <div className="overflow-x-auto max-h-40 overflow-y-auto">
                      <table className="w-full text-left border-collapse mono text-[10px]">
                        <thead>
                          <tr className="border-b border-slate-800 text-slate-400">
                            <th className="py-1 pr-2">地块 ID</th>
                            <th className="py-1 pr-2">行星</th>
                            <th className="py-1 pr-2">槽位</th>
                            <th className="py-1 pr-2">地形</th>
                            <th className="py-1 pr-2 text-right">占用/容量</th>
                            <th className="py-1 text-right">建筑数</th>
                          </tr>
                        </thead>
                        <tbody>
                          {(selectedCompany.plots ?? []).map((pl) => (
                            <tr key={pl.id} className="border-b border-slate-800/50">
                              <td className="py-1 pr-2">#{pl.id}</td>
                              <td className="py-1 pr-2">{pl.planet_id}</td>
                              <td className="py-1 pr-2">S{pl.slot_id}</td>
                              <td className="py-1 pr-2">{pl.terrain_name}</td>
                              <td className="py-1 pr-2 text-right">{pl.used_slots}/{pl.capacity}</td>
                              <td className="py-1 text-right">{pl.buildings_count}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>

                {/* Ground & Station Inventories */}
                <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
                  <div className="font-medium text-slate-200 mb-1.5">地面与空间站库存</div>
                  <div className="grid grid-cols-1 md:grid-cols-2 gap-2 text-[10px] mono">
                    <div>
                      <div className="text-slate-400 mb-1">地面库存</div>
                      {Object.keys(selectedCompany.ground_inv ?? {}).length === 0 ? (
                        <div className="text-slate-500">空</div>
                      ) : (
                        <div className="space-y-1.5 max-h-48 overflow-y-auto">
                          {Object.entries(selectedCompany.ground_inv ?? {}).map(([pid, inv]) => (
                            <div key={pid} className="border border-slate-800/70 rounded p-1.5 bg-[#151a22]">
                              <div className="text-sky-300 font-semibold mb-0.5">{pid}</div>
                              <div className="flex flex-wrap gap-x-2.5 gap-y-0.5 text-slate-300">
                                {Object.entries(inv)
                                  .sort((a, b) => b[1] - a[1])
                                  .map(([iid, q]) => (
                                    <span key={iid}>
                                      {catalog.itemName(iid)} <span className="text-emerald-300">{fmt(q)}</span>
                                    </span>
                                  ))}
                              </div>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                    <div>
                      <div className="text-slate-400 mb-1">空间站库存</div>
                      {Object.keys(selectedCompany.station_inv ?? {}).length === 0 ? (
                        <div className="text-slate-500">空</div>
                      ) : (
                        <div className="space-y-1.5 max-h-48 overflow-y-auto">
                          {Object.entries(selectedCompany.station_inv ?? {}).map(([sid, inv]) => (
                            <div key={sid} className="border border-slate-800/70 rounded p-1.5 bg-[#151a22]">
                              <div className="text-amber-300 font-semibold mb-0.5">{sid}</div>
                              <div className="flex flex-wrap gap-x-2.5 gap-y-0.5 text-slate-300">
                                {Object.entries(inv)
                                  .sort((a, b) => b[1] - a[1])
                                  .map(([iid, q]) => (
                                    <span key={iid}>
                                      {catalog.itemName(iid)} <span className="text-emerald-300">{fmt(q)}</span>
                                    </span>
                                  ))}
                              </div>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  </div>
                </div>
              </div>
            ) : (
              <div className="p-4 text-slate-500">暂无公司数据</div>
            )}
          </div>
        )}

        {tab === 'planets' && (
          <div className="space-y-3">
            <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
              <div className="font-medium text-slate-200 mb-2">行星总览（{data?.planets?.length ?? 0}）</div>
              <div className="overflow-x-auto">
                <table className="w-full text-left border-collapse mono text-[10px]">
                  <thead>
                    <tr className="border-b border-slate-800 text-slate-400">
                      <th className="py-1 pr-2">行星</th>
                      <th className="py-1 pr-2 text-right">等级</th>
                      <th className="py-1 pr-2 text-right">人口</th>
                      <th className="py-1 pr-2 text-right">繁荣度</th>
                      <th className="py-1 pr-2 text-right">国库 Cr</th>
                      <th className="py-1 pr-2 text-right">地价 Cr</th>
                      <th className="py-1 pr-2 text-right">空地</th>
                      <th className="py-1 text-right">垃圾</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(data?.planets ?? []).map((p) => (
                      <tr key={p.id} className="border-b border-slate-800/50">
                        <td className="py-1 pr-2">{p.name} ({p.id})</td>
                        <td className="py-1 pr-2 text-right">T{p.wealth_tier}</td>
                        <td className="py-1 pr-2 text-right">{fmt(p.population)}</td>
                        <td className="py-1 pr-2 text-right">{(p.prosperity * 100).toFixed(1)}%</td>
                        <td className="py-1 pr-2 text-right text-emerald-300">{fmt(p.treasury, 0)}</td>
                        <td className="py-1 pr-2 text-right">{fmt(p.primary_land_price, 0)}</td>
                        <td className="py-1 pr-2 text-right">{p.unclaimed_plots}</td>
                        <td className="py-1 text-right">{p.waste_backlog}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>

            <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
              <div className="font-medium text-slate-200 mb-2">在途航班（{data?.in_flight?.length ?? 0}）</div>
              <div className="overflow-x-auto max-h-48 overflow-y-auto">
                <table className="w-full text-left border-collapse mono text-[10px]">
                  <thead>
                    <tr className="border-b border-slate-800 text-slate-400">
                      <th className="py-1 pr-2">飞船</th>
                      <th className="py-1 pr-2">公司</th>
                      <th className="py-1 pr-2">航线</th>
                      <th className="py-1">到达 Tick</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(data?.in_flight ?? []).map((f, idx) => (
                      <tr key={`${f.ship_id}-${idx}`} className="border-b border-slate-800/50">
                        <td className="py-1 pr-2">#{f.ship_id}</td>
                        <td className="py-1 pr-2">{f.owner_id}</td>
                        <td className="py-1 pr-2">{f.from} → {f.to}</td>
                        <td className="py-1">T#{f.arrival_tick}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>

            <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
              <div className="font-medium text-slate-200 mb-2">最近成交（{data?.recent_trades?.length ?? 0}）</div>
              <div className="overflow-x-auto max-h-56 overflow-y-auto">
                <table className="w-full text-left border-collapse mono text-[10px]">
                  <thead>
                    <tr className="border-b border-slate-800 text-slate-400">
                      <th className="py-1 pr-2">Tick</th>
                      <th className="py-1 pr-2">站点</th>
                      <th className="py-1 pr-2">物品</th>
                      <th className="py-1 pr-2 text-right">数量</th>
                      <th className="py-1 pr-2 text-right">单价</th>
                      <th className="py-1">买方 ← 卖方</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(data?.recent_trades ?? []).map((t, idx) => (
                      <tr key={idx} className="border-b border-slate-800/50">
                        <td className="py-1 pr-2">T#{t.tick}</td>
                        <td className="py-1 pr-2">{t.station_id}</td>
                        <td className="py-1 pr-2">{catalog.itemName(t.item_id)}</td>
                        <td className="py-1 pr-2 text-right">{t.qty}</td>
                        <td className="py-1 pr-2 text-right">{fmt(t.price, 2)}</td>
                        <td className="py-1">{t.buyer_id} ← {t.seller_id}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          </div>
        )}

        {tab === 'accounts' && (
          <div className="space-y-3">
            <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
              <div className="font-medium text-slate-200 mb-2">用户账号管理（{data?.accounts?.length ?? 0}）</div>
              <div className="overflow-x-auto">
                <table className="w-full text-left border-collapse mono text-[10px]">
                  <thead>
                    <tr className="border-b border-slate-800 text-slate-400">
                      <th className="py-1 pr-2">ID</th>
                      <th className="py-1 pr-2">昵称 / 邮箱</th>
                      <th className="py-1 pr-2">公司</th>
                      <th className="py-1 pr-2">状态</th>
                      <th className="py-1 pr-2">脚本</th>
                      <th className="py-1">操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(data?.accounts ?? []).map((u) => (
                      <tr key={u.id} className="border-b border-slate-800/50">
                        <td className="py-1 pr-2">#{u.id}</td>
                        <td className="py-1 pr-2">{u.nickname} <span className="text-slate-500">({u.email})</span></td>
                        <td className="py-1 pr-2">{u.company_name} ({u.company_id})</td>
                        <td className="py-1 pr-2">{u.status}</td>
                        <td className="py-1 pr-2">{u.script_enabled ? '启用' : '停用'}</td>
                        <td className="py-1 flex flex-wrap gap-1">
                          {u.company_id && (
                            <>
                              <button
                                onClick={async () => {
                                  const payload = await accountApi.adminPlayerSandbox(u.company_id);
                                  setSandboxView({ companyId: u.company_id, payload });
                                }}
                                className="pill-btn py-0 px-1.5 text-[9px]"
                              >
                                沙盒
                              </button>
                              <button
                                onClick={async () => {
                                  await accountApi.adminScriptToggle(u.company_id, !u.script_enabled);
                                  void load(true);
                                }}
                                className="pill-btn py-0 px-1.5 text-[9px]"
                              >
                                {u.script_enabled ? '停脚本' : '启脚本'}
                              </button>
                            </>
                          )}
                          {u.email !== user.email && (
                            <>
                              <button
                                onClick={async () => {
                                  await accountApi.adminUserStatus(u.id, u.status === 'active' ? 'banned' : 'active');
                                  void load(true);
                                }}
                                className="pill-btn py-0 px-1.5 text-[9px] text-amber-300"
                              >
                                {u.status === 'active' ? '封禁' : '解封'}
                              </button>
                              <button
                                onClick={async () => {
                                  await accountApi.adminUserKick(u.id);
                                  setActionMsg(`已踢出用户 #${u.id}`);
                                }}
                                className="pill-btn py-0 px-1.5 text-[9px] text-rose-300"
                              >
                                踢下线
                              </button>
                            </>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>

            {sandboxView && (
              <div className="p-2.5 rounded border border-sky-500/40 bg-[#131822]">
                <div className="flex justify-between items-center mb-1.5">
                  <span className="font-medium text-sky-300">沙盒详情：{sandboxView.companyId}</span>
                  <button onClick={() => setSandboxView(null)} className="text-[10px] underline text-slate-400">关闭</button>
                </div>
                <pre className="text-[10px] mono text-slate-300 max-h-64 overflow-auto whitespace-pre-wrap">
                  {JSON.stringify(sandboxView.payload, null, 2)}
                </pre>
              </div>
            )}
          </div>
        )}

        {tab === 'sim' && (
          <div className="space-y-3">
            <div className="p-3 rounded border border-slate-800 bg-[#1a2029] flex flex-wrap items-center gap-2">
              <button
                onClick={() => void handleSimControl(data?.paused ? 'resume' : 'pause')}
                className="pill-btn flex items-center gap-1 text-[10px]"
              >
                {data?.paused ? <Play className="w-3 h-3 text-emerald-400" /> : <Pause className="w-3 h-3 text-amber-400" />}
                {data?.paused ? '恢复运行' : '暂停仿真'}
              </button>
              <button
                onClick={() => void handleSimControl('step')}
                className="pill-btn flex items-center gap-1 text-[10px]"
              >
                <SkipForward className="w-3 h-3" />
                单步 +1t
              </button>
              <div className="flex items-center gap-1 ml-2">
                <span className="text-[10px] text-slate-400">Tick 间隔(ms):</span>
                <input
                  type="number"
                  min={0}
                  max={60000}
                  value={tickMsInput}
                  onChange={(e) => setTickMsInput(e.target.value)}
                  className="w-20 bg-[#13171f] border border-slate-700 rounded-sm px-2 py-0.5 mono text-[10px]"
                />
                <button
                  onClick={() => void handleSimControl('speed')}
                  className="pill-btn text-[10px]"
                >
                  应用速度
                </button>
                <button
                  onClick={() => {
                    setTickMsInput('1000');
                    void api.simControl('speed', 1000, false).then(() => {
                      setActionMsg('已切换为 正常 (1秒/回合)');
                      void load(true);
                    });
                  }}
                  className={`pill-btn text-[10px] ${
                    !data?.headless_fast && data?.tick_ms === 1000
                      ? 'text-emerald-200 border-emerald-400 bg-emerald-500/20'
                      : 'text-emerald-300 border-emerald-500/40'
                  }`}
                >
                  正常 (1秒)
                </button>
                <button
                  onClick={() => {
                    setTickMsInput('0');
                    void api.simControl('speed', 0, false).then(() => {
                      setActionMsg('已切换为 最快模式 (0ms)');
                      void load(true);
                    });
                  }}
                  className={`pill-btn text-[10px] ${
                    !data?.headless_fast && data?.tick_ms === 0
                      ? 'text-sky-200 border-sky-400 bg-sky-500/20'
                      : 'text-sky-300 border-sky-500/40'
                  }`}
                >
                  最快 (0ms)
                </button>
                <button
                  onClick={() => {
                    setTickMsInput('0');
                    void api.simControl('speed', 0, true).then(() => {
                      setActionMsg('已切换为 去前端最快 (跳过WS广播与流水落盘，每1000t存档)');
                      void load(true);
                    });
                  }}
                  className={`pill-btn text-[10px] ${
                    data?.headless_fast
                      ? 'text-amber-200 border-amber-400 bg-amber-500/20'
                      : 'text-amber-300 border-amber-500/40'
                  }`}
                  title="跳过全部前端WS广播、跳过交易流水落盘（每1000t存世界快照），用于高速经济压测"
                >
                  去前端最快
                </button>
              </div>
              <div className="ml-auto">
                {confirmReset ? (
                  <div className="flex items-center gap-1.5">
                    <span className="text-rose-300 text-[10px] flex items-center gap-1">
                      <ShieldAlert className="w-3 h-3" />
                      确认清空世界？
                    </span>
                    <button
                      onClick={() => void handleSimControl('reset')}
                      className="pill-btn bg-rose-500/25 border-rose-400 text-rose-100 text-[10px]"
                    >
                      确认重置
                    </button>
                    <button onClick={() => setConfirmReset(false)} className="pill-btn text-[10px]">
                      取消
                    </button>
                  </div>
                ) : (
                  <button
                    onClick={() => setConfirmReset(true)}
                    className="pill-btn flex items-center gap-1 text-[10px] text-rose-400 border-rose-500/40"
                  >
                    <RotateCcw className="w-3 h-3" />
                    重置世界
                  </button>
                )}
              </div>
            </div>

            <div className="p-2.5 rounded border border-slate-800 bg-[#1a2029]">
              <div className="font-medium text-slate-200 mb-1.5">系统日志（最近 {data?.sys_logs?.length ?? 0} 条）</div>
              <div className="max-h-72 overflow-auto mono text-[10px] space-y-0.5">
                {(data?.sys_logs ?? []).map((l, i) => (
                  <div key={i} className={l.level === 'error' ? 'text-rose-300' : 'text-slate-300'}>
                    <span className="text-slate-500 mr-1.5">T#{l.tick ?? '—'}</span>
                    <span>{l.message}</span>
                  </div>
                ))}
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
