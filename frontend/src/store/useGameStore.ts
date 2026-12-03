import { create } from 'zustand';
import { api } from '../api/client';
import type { ConsoleValue } from '../utils/consoleFormat';
import type {
  IntentPayload,
  MarketBookResp,
  ProductionPack,
  RejectedIntent,
  ScriptsResp,
  StateResponse,
} from '../types/meridian';

export interface LogHistoryLine {
  tick: number;
  level: 'log' | 'warn' | 'error' | 'system' | 'input' | 'result';
  message: string;
  values?: ConsoleValue[];
}

export interface ActionNotice {
  id: number;
  level: 'info' | 'success' | 'error';
  tick: number;
  message: string;
}

const ACTION_LABEL_ZH: Record<string, string> = {
  buyPlot: '购买地块',
  listLand: '挂牌出售地块',
  cancelLand: '取消地块挂牌',
  buildFacility: '建造设施',
  demolishFacility: '拆除设施',
  setRecipe: '切换配方',
  toggleBuilding: '切换运行状态',
  setActive: '切换运行状态',
  createOrder: '提交挂单',
  cancelOrder: '撤单',
  dealOrder: '吃单成交',
  dispatch: '派遣飞船',
  rescueShip: '银行救援移动',
  refuelShip: '飞船加油',
  repair: '维修飞船',
  repairBuilding: '维修工厂',
  deployShip: '部署飞船',
  packShip: '打包飞船',
  bank: '银行操作',
};

const REASON_ZH_RULES: Array<[RegExp, string]> = [
  [/insufficient repair parts/i, '维修件不足'],
  [/insufficient cash|not enough cash/i, '现金不足'],
  [/not enough fuel|insufficient fuel/i, '燃料不足'],
  [/insufficient.*inventory|not enough resources|insufficient.*materials|insufficient.*hulls/i, '物资或库存不足'],
  [/insufficient.*storage|storage full|no room/i, '仓库空间不足'],
  [/ship is in flight|busy/i, '飞船正在航行或忙碌中'],
  [/already at full durability/i, '耐久已满，无需维修'],
  [/only tier 3\+ factories require repair/i, '仅 T3 及以上工厂需要维修'],
  [/not building owner|not owner/i, '非设施或飞船所有者'],
  [/not found/i, '目标不存在'],
  [/invalid or non-deployable ship_type/i, '该飞船类型不可部署'],
  [/invalid/i, '参数或目标无效'],
  [/no route/i, '无直达航线'],
  [/exceeds.*capacity|overload/i, '超出货舱载重上限'],
  [/slots/i, '地块槽位不足'],
  [/cargo.*not empty|non-empty cargo/i, '货舱未清空'],
];

function translateUiErrorText(raw: string): string {
  for (const [re, zh] of REASON_ZH_RULES) {
    if (re.test(raw)) return zh;
  }
  return raw;
}

function formatUiRejection(code: number, act: string, reason: string): string {
  const actZh = ACTION_LABEL_ZH[act] ?? act;
  const reasonZh = translateUiErrorText(reason);
  const codeHint =
    code === -3 ? '资源不足'
      : code === -4 ? '目标忙碌'
        : code === -2 ? '权限不足'
          : code === -5 ? '目标不存在'
            : code === -1 ? '参数无效'
              : '操作失败';
  return `${actZh}失败：${reasonZh || codeHint}`;
}

export interface QuoteSample {
  tick: number;
  price: number;
}

export interface FocusState {
  planetId?: string;
  locationId?: string;
  stationId?: string;
  itemId?: string;
}

/**
 * Only the books someone is actually watching get a price series. Previously every station/item
 * pair in the world accumulated 500 samples, which is O(stations × items × 500) of retained memory
 * for data no panel ever read.
 */
function mergeQuoteHistory(
  prev: Record<string, QuoteSample[]>,
  state: StateResponse,
  watched?: Record<string, unknown>,
): Record<string, QuoteSample[]> {
  const next: Record<string, QuoteSample[]> = watched ? {} : { ...prev };
  const t = state.tick;
  for (const row of state.market_tickers ?? []) {
    const key = `${row.station_id}::${row.item_id}`;
    if (watched && !(key in watched)) continue;
    const arr = next[key] ?? [];
    const last = arr[arr.length - 1];
    if (!last || t < last.tick) {
      next[key] = [{ tick: t, price: row.last_price }];
    } else if (last.tick < t) {
      next[key] = [...arr, { tick: t, price: row.last_price }].slice(-500);
    } else if (last.price !== row.last_price) {
      next[key] = [...arr.slice(0, -1), { tick: t, price: row.last_price }];
    }
  }
  return next;
}

const FOLDERS_STORAGE_KEY = 'meridian.script_folders.v1';
const DRAFT_STORAGE_PREFIX = 'meridian.script_draft.v1.';

interface StoredScriptDraft {
  modules: Record<string, string>;
  activeModule?: string;
}

function loadScriptDraft(companyId: string): StoredScriptDraft | null {
  try {
    const raw = window.localStorage.getItem(`${DRAFT_STORAGE_PREFIX}${companyId}`);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object') return null;
    const obj = parsed as { modules?: unknown; activeModule?: unknown };
    if (!obj.modules || typeof obj.modules !== 'object' || Array.isArray(obj.modules)) return null;
    const cleanMods: Record<string, string> = {};
    for (const [k, v] of Object.entries(obj.modules)) {
      if (typeof v === 'string') cleanMods[k] = v;
    }
    if (Object.keys(cleanMods).length === 0) return null;
    return {
      modules: cleanMods,
      activeModule: typeof obj.activeModule === 'string' ? obj.activeModule : undefined,
    };
  } catch {
    return null;
  }
}

function saveScriptDraft(companyId: string, modules: Record<string, string>, activeModule: string): void {
  try {
    window.localStorage.setItem(
      `${DRAFT_STORAGE_PREFIX}${companyId}`,
      JSON.stringify({ modules, activeModule, savedAt: Date.now() }),
    );
  } catch {
    // ignore quota errors
  }
}

function clearScriptDraft(companyId: string): void {
  try {
    window.localStorage.removeItem(`${DRAFT_STORAGE_PREFIX}${companyId}`);
  } catch {
    // ignore
  }
}

function modulesEqual(a: Record<string, string>, b: Record<string, string>): boolean {
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  for (const k of ka) {
    if (a[k] !== b[k]) return false;
  }
  return true;
}

function resolveInitialDraftState(
  companyId: string,
  serverMods: Record<string, string>,
  currentActive: string,
): { draftModules: Record<string, string>; scriptDirty: boolean; activeScriptModule: string } {
  const stored = loadScriptDraft(companyId);
  if (stored && !modulesEqual(stored.modules, serverMods)) {
    const active =
      stored.activeModule && stored.modules[stored.activeModule] !== undefined
        ? stored.activeModule
        : stored.modules[currentActive] !== undefined
          ? currentActive
          : stored.modules.main !== undefined
            ? 'main'
            : Object.keys(stored.modules)[0] ?? 'main';
    return { draftModules: stored.modules, scriptDirty: true, activeScriptModule: active };
  }
  if (stored) {
    clearScriptDraft(companyId);
  }
  const active =
    serverMods[currentActive] !== undefined
      ? currentActive
      : serverMods.main !== undefined
        ? 'main'
        : Object.keys(serverMods)[0] ?? 'main';
  return { draftModules: serverMods, scriptDirty: false, activeScriptModule: active };
}

function loadFolders(): string[] {
  try {
    const raw = window.localStorage.getItem(FOLDERS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) return parsed.filter((x) => typeof x === 'string');
    }
  } catch {
    // ignore
  }
  return [];
}

function saveFolders(folders: string[]): void {
  try {
    window.localStorage.setItem(FOLDERS_STORAGE_KEY, JSON.stringify(folders));
  } catch {
    // ignore
  }
}

interface GameStore {
  catalog: ProductionPack | null;
  state: StateResponse | null;
  scripts: ScriptsResp | null;
  draftModules: Record<string, string>;
  activeScriptModule: string;
  scriptDirty: boolean;
  scriptFolders: string[];
  books: Record<string, MarketBookResp>;
  quoteHistory: Record<string, QuoteSample[]>;
  watchedBooks: Record<string, { stationId: string; itemId: string; refs: number }>;
  companyId: string;
  /** Last entity the player interacted with, used to open new panes without hardcoded defaults. */
  lastFocus: FocusState;
  touchFocus: (patch: FocusState) => void;
  wsStatus: 'connecting' | 'connected' | 'disconnected';
  consoleHistory: LogHistoryLine[];
  actionNotices: ActionNotice[];
  tutorialOpen: boolean;
  tutorialStep: number;
  tutorialHighlight: string | null;
  tutorialTraded: boolean;
  lastError: string | null;

  init: () => Promise<void>;
  refreshState: () => Promise<void>;
  refreshScripts: () => Promise<void>;
  watchBook: (stationId: string, itemId: string) => () => void;
  fetchBook: (stationId: string, itemId: string) => Promise<void>;
  sendIntent: (intent: IntentPayload) => Promise<void>;
  dismissActionNotice: (id: number) => void;
  clearActionNotices: () => void;
  openTutorial: () => void;
  closeTutorial: (markDone?: boolean) => void;
  setTutorialStep: (step: number) => void;
  setTutorialHighlight: (target: string | null) => void;
  simControl: (action: 'pause' | 'resume' | 'step' | 'speed' | 'reset', tickMs?: number) => Promise<void>;
  saveScripts: (modules: Record<string, string>, enabled?: boolean) => Promise<void>;
  saveDraftScripts: () => Promise<void>;
  discardDraftScripts: () => void;
  saveMemory: (memoryJson: string) => Promise<void>;
  setActiveScriptModule: (name: string) => void;
  updateDraftModule: (name: string, code: string) => void;
  createDraftModule: (name: string, code?: string) => void;
  renameDraftModule: (oldName: string, newName: string) => void;
  deleteDraftModule: (name: string) => void;
  createScriptFolder: (folderPath: string) => void;
  renameScriptFolder: (oldPath: string, newPath: string) => void;
  deleteScriptFolder: (folderPath: string) => void;
  appendConsoleLines: (lines: LogHistoryLine[]) => void;
  clearConsole: () => void;
  setCompanyId: (cid: string) => void;
  clearError: () => void;
}

let wsInstance: WebSocket | null = null;
let reconnectTimer: number | null = null;
let tickSyncInFlight = false;
let tickSyncPending = false;
let bookSeqCounter = 0;
let bookRotation = 0;
let actionNoticeSeq = 1;
const actionNoticeTimers: Record<number, number> = {};
interface PendingUiIntent {
  id: number;
  targetTick: number;
  actionNorm: string;
  label: string;
}
let pendingUiIntents: PendingUiIntent[] = [];
/** Upper bound of book refreshes started in a single tick. */
const MAX_BOOK_FETCH_PER_TICK = 6;
const latestBookSeq: Record<string, number> = {};

function describeIntent(intent: IntentPayload): string {
  if ('CreateOrder' in intent) {
    const o = intent.CreateOrder;
    return `${o.side === 'buy' ? '买入' : '卖出'}挂单 ${o.item_id} × ${o.qty} @ ${(o.price / 10_000).toFixed(2)} (${o.station_id})`;
  }
  if ('CancelOrder' in intent) return `撤单 #${intent.CancelOrder.order_id}`;
  if ('DealOrder' in intent) return `吃单 #${intent.DealOrder.order_id} × ${intent.DealOrder.amount}`;
  if ('SetRecipe' in intent) return `切换建筑 #${intent.SetRecipe.building_id} 配方为 ${intent.SetRecipe.recipe_id}`;
  if ('ToggleBuilding' in intent) {
    return `${intent.ToggleBuilding.active ? '启动' : '待机'}建筑 #${intent.ToggleBuilding.building_id}`;
  }
  if ('BuildFacility' in intent) {
    return `地块 #${intent.BuildFacility.plot_id} 建造 ${intent.BuildFacility.building_type}`;
  }
  if ('DemolishFacility' in intent) return `拆除建筑 #${intent.DemolishFacility.building_id}`;
  if ('BuyPlot' in intent) {
    const b = intent.BuyPlot;
    return b.listing_id !== null
      ? `购买二手挂牌地块 #${b.listing_id}`
      : `购买 ${b.planet_id} 一手空地 #${b.slot_id ?? '?'}`;
  }
  if ('DispatchShip' in intent) {
    const d = intent.DispatchShip;
    return `飞船 #${d.ship_id} 发往 ${d.to}`;
  }
  if ('RepairShip' in intent) return `维修飞船 #${intent.RepairShip.ship_id}`;
  if ('BankOp' in intent) {
    const labels = { deposit: '存款', withdraw: '取款', borrow: '借款', repay: '还款' } as const;
    return `央行${labels[intent.BankOp.op]} ${(intent.BankOp.amount / 10_000).toFixed(2)} Cr`;
  }
  return '执行动作';
}

const TUTORIAL_DONE_PREFIX = 'meridian.tutorial.done.v1:';

function isTutorialDone(companyId: string): boolean {
  try {
    return window.localStorage.getItem(`${TUTORIAL_DONE_PREFIX}${companyId}`) === '1';
  } catch {
    return false;
  }
}

function setTutorialDone(companyId: string, done: boolean): void {
  try {
    const key = `${TUTORIAL_DONE_PREFIX}${companyId}`;
    if (done) window.localStorage.setItem(key, '1');
    else window.localStorage.removeItem(key);
  } catch {
    // ignore storage quota errors
  }
}

export const useGameStore = create<GameStore>((set, get) => ({
  catalog: null,
  state: null,
  scripts: null,
  draftModules: {},
  activeScriptModule: 'main',
  scriptDirty: false,
  scriptFolders: loadFolders(),
  books: {},
  quoteHistory: {},
  watchedBooks: {},
  companyId: 'player1',
  lastFocus: {},
  wsStatus: 'connecting',
  consoleHistory: [],
  actionNotices: [],
  tutorialOpen: false,
  tutorialStep: 0,
  tutorialHighlight: null,
  tutorialTraded: false,
  lastError: null,

  init: async () => {
    try {
      const cid = get().companyId;
      const [catalog, state, scripts] = await Promise.all([
        api.getCatalog(),
        api.getState(cid),
        api.getScripts(cid).catch(() => null),
      ]);
      const mods = scripts?.modules ?? {};
      const comp = state.player_snapshot?.company;
      const isFreshStarter =
        !!comp &&
        comp.buildings.length === 0 &&
        comp.open_orders.length === 0 &&
        !comp.plots.some((p) => p.used_slots > 0);
      const shouldAutoTutorial = isFreshStarter && !isTutorialDone(cid);
      set((prev) => {
        const tutorialPatch = shouldAutoTutorial
          ? { tutorialOpen: true, tutorialStep: 0 }
          : {};
        if (prev.scriptDirty) {
          return {
            catalog,
            state,
            scripts,
            quoteHistory: mergeQuoteHistory(prev.quoteHistory, state, prev.watchedBooks),
            lastError: null,
            ...tutorialPatch,
          };
        }
        const resolved = resolveInitialDraftState(prev.companyId, mods, prev.activeScriptModule);
        return {
          catalog,
          state,
          scripts,
          quoteHistory: mergeQuoteHistory(prev.quoteHistory, state, prev.watchedBooks),
          draftModules: resolved.draftModules,
          scriptDirty: resolved.scriptDirty,
          activeScriptModule: resolved.activeScriptModule,
          lastError: null,
          ...tutorialPatch,
        };
      });
    } catch (e) {
      set({ lastError: e instanceof Error ? e.message : String(e) });
    }

    const connectWs = () => {
      if (wsInstance && wsInstance.readyState <= WebSocket.OPEN) return;
      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const ws = new WebSocket(`${proto}//${window.location.host}/ws`);
      wsInstance = ws;
      set({ wsStatus: 'connecting' });

      ws.onopen = () => set({ wsStatus: 'connected' });
      ws.onclose = () => {
        set({ wsStatus: 'disconnected' });
        if (reconnectTimer) window.clearTimeout(reconnectTimer);
        reconnectTimer = window.setTimeout(connectWs, 2000);
      };
      ws.onerror = () => set({ wsStatus: 'disconnected' });
      ws.onmessage = async (ev) => {
        try {
          const msg = JSON.parse(ev.data as string);
          if (msg.kind === 'init' && msg.state) {
            const initState = msg.state as StateResponse;
            set((prev) => {
              const rolledBack = prev.state !== null && initState.tick < prev.state.tick;
              return {
                state: initState,
                books: rolledBack ? {} : prev.books,
                quoteHistory: mergeQuoteHistory(
                  rolledBack ? {} : prev.quoteHistory,
                  initState,
                  prev.watchedBooks,
                ),
              };
            });
            return;
          }
          if (msg.kind === 'tick') {
            const cid = get().companyId;
            const playerOut = msg.player_outputs?.[cid];
            const additions: LogHistoryLine[] = [];
            if (playerOut?.logs) {
              for (const l of playerOut.logs) {
                additions.push({ tick: msg.tick, level: l.level, message: l.message });
              }
            }
            if (playerOut?.error) {
              additions.push({ tick: msg.tick, level: 'error', message: playerOut.error });
            }

            const manualRejections = (
              (msg.company_rejections?.[cid] as RejectedIntent[] | undefined) ?? []
            ).filter((r) => r.action.startsWith('manual:'));

            // Match queued UI actions that were scheduled for <= msg.tick against rejections
            const successNotices: ActionNotice[] = [];
            if (pendingUiIntents.length > 0 || manualRejections.length > 0) {
              const due = pendingUiIntents.filter((p) => p.targetTick <= msg.tick);
              pendingUiIntents = pendingUiIntents.filter((p) => p.targetTick > msg.tick);
              const unmatchedRejNorms = manualRejections.map((r) =>
                r.action.replace(/^manual:/, '').replace(/[^a-z0-9]/gi, '').toLowerCase(),
              );
              for (const p of due) {
                const hitIdx = unmatchedRejNorms.findIndex(
                  (norm) => norm === p.actionNorm || norm.includes(p.actionNorm) || p.actionNorm.includes(norm),
                );
                if (hitIdx >= 0) {
                  unmatchedRejNorms.splice(hitIdx, 1);
                } else {
                  additions.push({
                    tick: msg.tick,
                    level: 'result',
                    message: `[UI] 已结算生效：${p.label}`,
                  });
                  const sid = actionNoticeSeq++;
                  actionNoticeTimers[sid] = window.setTimeout(() => {
                    get().dismissActionNotice(sid);
                  }, 4000);
                  successNotices.push({
                    id: sid,
                    level: 'success',
                    tick: msg.tick,
                    message: `操作成功：${p.label}`,
                  });
                }
              }
              for (const r of manualRejections) {
                const act = r.action.replace(/^manual:/, '');
                additions.push({
                  tick: msg.tick,
                  level: 'error',
                  message: `[UI] 结算拒绝 [${r.code}]：${act}(${r.target}) — ${r.reason}`,
                });
              }
            }

            if (additions.length > 0) {
              set((prev) => ({
                consoleHistory: [...prev.consoleHistory, ...additions].slice(-500),
              }));
            }

            if (manualRejections.length > 0 || successNotices.length > 0) {
              const errNotices: ActionNotice[] = manualRejections.map((r) => {
                const id = actionNoticeSeq++;
                const act = r.action.replace(/^manual:/, '');
                actionNoticeTimers[id] = window.setTimeout(() => {
                  get().dismissActionNotice(id);
                }, 12_000);
                return {
                  id,
                  level: 'error',
                  tick: msg.tick,
                  message: formatUiRejection(r.code, act, r.reason),
                };
              });
              set((prev) => ({
                actionNotices: [...prev.actionNotices, ...successNotices, ...errNotices].slice(-6),
              }));
            }

            if (tickSyncInFlight) {
              tickSyncPending = true;
              return;
            }
            tickSyncInFlight = true;
            try {
              do {
                tickSyncPending = false;
                const companyId = get().companyId;
                // Cap the per-tick fanout: one HTTP request per watched book per tick does not
                // scale past a handful of panes, so rotate through the watched set instead.
                const allWatched = Object.values(get().watchedBooks);
                const budget = MAX_BOOK_FETCH_PER_TICK;
                const offset = allWatched.length > budget ? bookRotation++ % allWatched.length : 0;
                const watched =
                  allWatched.length <= budget
                    ? allWatched
                    : [...allWatched.slice(offset), ...allWatched.slice(0, offset)].slice(0, budget);
                const bookSeqs = watched.map((w) => {
                  const key = `${w.stationId}::${w.itemId}`;
                  const seq = ++bookSeqCounter;
                  latestBookSeq[key] = seq;
                  return { ...w, key, seq };
                });

                const [nextState, bookResults] = await Promise.all([
                  api.getState(companyId).catch(() => null),
                  Promise.all(
                    bookSeqs.map(async (entry) => {
                      try {
                        const book = await api.getMarketBook(entry.stationId, entry.itemId);
                        return { key: entry.key, seq: entry.seq, book };
                      } catch {
                        return null;
                      }
                    }),
                  ),
                ]);

                set((prev) => {
                  const rolledBack =
                    nextState !== null && prev.state !== null && nextState.tick < prev.state.tick;
                  const nextBooks = rolledBack ? {} : { ...prev.books };
                  for (const res of bookResults) {
                    if (res && latestBookSeq[res.key] === res.seq) {
                      nextBooks[res.key] = res.book;
                    }
                  }
                  if (!nextState) {
                    return { books: nextBooks };
                  }
                  return {
                    state: nextState,
                    books: nextBooks,
                    quoteHistory: mergeQuoteHistory(
                      rolledBack ? {} : prev.quoteHistory,
                      nextState,
                      prev.watchedBooks,
                    ),
                    scripts:
                      prev.scripts && nextState.last_player_output
                        ? {
                            ...prev.scripts,
                            memory_json: nextState.last_player_output.memory_json,
                            last_output: nextState.last_player_output,
                          }
                        : prev.scripts,
                  };
                });
              } while (tickSyncPending);
            } finally {
              tickSyncInFlight = false;
            }
          }
        } catch {
          // ignore malformed frames
        }
      };
    };

    connectWs();
  },

  refreshState: async () => {
    try {
      const state = await api.getState(get().companyId);
      set((prev) => ({
        state,
        quoteHistory: mergeQuoteHistory(prev.quoteHistory, state, prev.watchedBooks),
        scripts:
          prev.scripts && state.last_player_output
            ? {
                ...prev.scripts,
                memory_json: state.last_player_output.memory_json,
                last_output: state.last_player_output,
              }
            : prev.scripts,
      }));
    } catch (e) {
      set({ lastError: e instanceof Error ? e.message : String(e) });
    }
  },

  refreshScripts: async () => {
    try {
      const cid = get().companyId;
      const scripts = await api.getScripts(cid);
      set((prev) => {
        if (prev.scriptDirty) return { scripts };
        const resolved = resolveInitialDraftState(cid, scripts.modules, prev.activeScriptModule);
        return {
          scripts,
          draftModules: resolved.draftModules,
          scriptDirty: resolved.scriptDirty,
          activeScriptModule: resolved.activeScriptModule,
        };
      });
    } catch (e) {
      set({ lastError: e instanceof Error ? e.message : String(e) });
    }
  },

  watchBook: (stationId, itemId) => {
    const key = `${stationId}::${itemId}`;
    set((prev) => {
      const cur = prev.watchedBooks[key];
      return {
        watchedBooks: {
          ...prev.watchedBooks,
          [key]: { stationId, itemId, refs: (cur?.refs ?? 0) + 1 },
        },
      };
    });
    void get().fetchBook(stationId, itemId);
    return () => {
      set((prev) => {
        const cur = prev.watchedBooks[key];
        if (!cur || cur.refs <= 1) {
          const next = { ...prev.watchedBooks };
          delete next[key];
          return { watchedBooks: next };
        }
        return {
          watchedBooks: {
            ...prev.watchedBooks,
            [key]: { ...cur, refs: cur.refs - 1 },
          },
        };
      });
    };
  },

  fetchBook: async (stationId, itemId) => {
    const key = `${stationId}::${itemId}`;
    const seq = ++bookSeqCounter;
    latestBookSeq[key] = seq;
    try {
      const book = await api.getMarketBook(stationId, itemId);
      if (latestBookSeq[key] !== seq) return;
      set((prev) => ({
        books: { ...prev.books, [key]: book },
      }));
    } catch (e) {
      set({ lastError: e instanceof Error ? e.message : String(e) });
    }
  },

  openTutorial: () => set({ tutorialOpen: true, tutorialStep: 0 }),

  closeTutorial: (markDone = true) => {
    if (markDone) {
      setTutorialDone(get().companyId, true);
    }
    set({ tutorialOpen: false, tutorialHighlight: null });
  },

  setTutorialStep: (step) => set({ tutorialStep: Math.max(0, step) }),

  setTutorialHighlight: (target) => set({ tutorialHighlight: target }),

  dismissActionNotice: (id) => {
    const timer = actionNoticeTimers[id];
    if (timer !== undefined) {
      window.clearTimeout(timer);
      delete actionNoticeTimers[id];
    }
    set((prev) => ({
      actionNotices: prev.actionNotices.filter((n) => n.id !== id),
    }));
  },

  clearActionNotices: () => {
    for (const k of Object.keys(actionNoticeTimers)) {
      const id = Number(k);
      window.clearTimeout(actionNoticeTimers[id]);
      delete actionNoticeTimers[id];
    }
    set({ actionNotices: [] });
  },

  sendIntent: async (intent) => {
    const label = describeIntent(intent);
    const actionNorm = (Object.keys(intent)[0] ?? '').replace(/[^a-z0-9]/gi, '').toLowerCase();
    try {
      const resp = await api.sendIntent(get().companyId, intent);
      const id = actionNoticeSeq++;
      const curTick = resp.tick ?? get().state?.tick ?? 0;
      const suffix = resp.paused
        ? '（当前仿真已暂停，恢复或单步后生效）'
        : `（等待 T#${curTick + 1} 结算）`;
      pendingUiIntents.push({
        id,
        targetTick: curTick + 1,
        actionNorm,
        label,
      });
      if (pendingUiIntents.length > 64) pendingUiIntents = pendingUiIntents.slice(-64);
      actionNoticeTimers[id] = window.setTimeout(() => {
        get().dismissActionNotice(id);
      }, 4000);
      const traded = 'CreateOrder' in intent || 'DealOrder' in intent;
      const uiLine: LogHistoryLine = {
        tick: curTick,
        level: 'system',
        message: `[UI] 已提交：${label}${suffix}`,
      };
      set((prev) => ({
        tutorialTraded: prev.tutorialTraded || traded,
        consoleHistory: [...prev.consoleHistory, uiLine].slice(-500),
        actionNotices: [
          ...prev.actionNotices,
          { id, level: 'info' as const, tick: curTick, message: `已提交：${label}${suffix}` },
        ].slice(-6),
      }));
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      const id = actionNoticeSeq++;
      const curTick = get().state?.tick ?? 0;
      actionNoticeTimers[id] = window.setTimeout(() => {
        get().dismissActionNotice(id);
      }, 12_000);
      const uiErrLine: LogHistoryLine = {
        tick: curTick,
        level: 'error',
        message: `[UI] 提交失败：${label} — ${msg}`,
      };
      set((prev) => ({
        lastError: msg,
        consoleHistory: [...prev.consoleHistory, uiErrLine].slice(-500),
        actionNotices: [
          ...prev.actionNotices,
          { id, level: 'error' as const, tick: curTick, message: `${label}提交失败：${translateUiErrorText(msg)}` },
        ].slice(-6),
      }));
    }
  },

  simControl: async (action, tickMs) => {
    try {
      await api.simControl(action, tickMs);
      if (action === 'reset') {
        for (const k of Object.keys(latestBookSeq)) delete latestBookSeq[k];
        pendingUiIntents = [];
        get().clearActionNotices();
        setTutorialDone(get().companyId, false);
        set({
          scriptDirty: false,
          consoleHistory: [],
          books: {},
          quoteHistory: {},
          tutorialTraded: false,
        });
        await get().refreshState();
        await get().refreshScripts();
      } else {
        await get().refreshState();
      }
      const watched = Object.values(get().watchedBooks);
      await Promise.all(watched.map((w) => get().fetchBook(w.stationId, w.itemId)));
    } catch (e) {
      set({ lastError: e instanceof Error ? e.message : String(e) });
    }
  },

  saveScripts: async (modules, enabled) => {
    try {
      const cid = get().companyId;
      await api.saveScripts(cid, modules, enabled);
      clearScriptDraft(cid);
      set({ scriptDirty: false, draftModules: modules });
      await get().refreshScripts();
    } catch (e) {
      set({ lastError: e instanceof Error ? e.message : String(e) });
    }
  },

  saveDraftScripts: async () => {
    const { draftModules, scripts } = get();
    const toSave = Object.keys(draftModules).length > 0 ? draftModules : (scripts?.modules ?? {});
    await get().saveScripts(toSave, scripts?.enabled ?? true);
  },

  discardDraftScripts: () => {
    const { companyId, scripts, activeScriptModule } = get();
    clearScriptDraft(companyId);
    const serverMods = scripts?.modules ?? { main: '' };
    const nextActive =
      serverMods[activeScriptModule] !== undefined
        ? activeScriptModule
        : serverMods.main !== undefined
          ? 'main'
          : Object.keys(serverMods)[0] ?? 'main';
    set({
      draftModules: serverMods,
      scriptDirty: false,
      activeScriptModule: nextActive,
    });
  },

  saveMemory: async (memoryJson) => {
    try {
      await api.saveMemory(get().companyId, memoryJson);
      await get().refreshScripts();
    } catch (e) {
      set({ lastError: e instanceof Error ? e.message : String(e) });
    }
  },

  setActiveScriptModule: (name) =>
    set((prev) => {
      if (prev.scriptDirty) {
        saveScriptDraft(prev.companyId, prev.draftModules, name);
      }
      return { activeScriptModule: name };
    }),

  updateDraftModule: (name, code) =>
    set((prev) => {
      const base =
        Object.keys(prev.draftModules).length > 0
          ? prev.draftModules
          : (prev.scripts?.modules ?? {});
      const next = { ...base, [name]: code };
      const dirty = !modulesEqual(next, prev.scripts?.modules ?? {});
      if (dirty) saveScriptDraft(prev.companyId, next, name);
      else clearScriptDraft(prev.companyId);
      return {
        draftModules: next,
        scriptDirty: dirty,
      };
    }),

  createDraftModule: (name, code) => {
    const clean = name.trim().replace(/^\/+|\/+$/g, '').replace(/\.js$/, '');
    if (!clean) return;
    set((prev) => {
      const base =
        Object.keys(prev.draftModules).length > 0
          ? prev.draftModules
          : (prev.scripts?.modules ?? {});
      const next = {
        ...base,
        [clean]: base[clean] ?? code ?? `// 模块 ${clean}.js\nexports.run = function () {\n  \n};\n`,
      };
      saveScriptDraft(prev.companyId, next, clean);
      return {
        draftModules: next,
        activeScriptModule: clean,
        scriptDirty: true,
      };
    });
  },

  renameDraftModule: (oldName, newName) => {
    const clean = newName.trim().replace(/^\/+|\/+$/g, '').replace(/\.js$/, '');
    if (!clean || clean === oldName) return;
    set((prev) => {
      const base =
        Object.keys(prev.draftModules).length > 0
          ? prev.draftModules
          : (prev.scripts?.modules ?? {});
      if (!(oldName in base) || clean in base) return prev;
      const next = { ...base };
      next[clean] = next[oldName];
      delete next[oldName];
      const nextActive = prev.activeScriptModule === oldName ? clean : prev.activeScriptModule;
      const dirty = !modulesEqual(next, prev.scripts?.modules ?? {});
      if (dirty) saveScriptDraft(prev.companyId, next, nextActive);
      else clearScriptDraft(prev.companyId);
      return {
        draftModules: next,
        activeScriptModule: nextActive,
        scriptDirty: dirty,
      };
    });
  },

  deleteDraftModule: (name) => {
    if (name === 'main') return;
    set((prev) => {
      const base =
        Object.keys(prev.draftModules).length > 0
          ? prev.draftModules
          : (prev.scripts?.modules ?? {});
      if (!(name in base)) return prev;
      const next = { ...base };
      delete next[name];
      const nextActive =
        prev.activeScriptModule === name
          ? (next.main !== undefined ? 'main' : Object.keys(next)[0] ?? 'main')
          : prev.activeScriptModule;
      const dirty = !modulesEqual(next, prev.scripts?.modules ?? {});
      if (dirty) saveScriptDraft(prev.companyId, next, nextActive);
      else clearScriptDraft(prev.companyId);
      return {
        draftModules: next,
        activeScriptModule: nextActive,
        scriptDirty: dirty,
      };
    });
  },

  createScriptFolder: (folderPath) => {
    const clean = folderPath.trim().replace(/^\/+|\/+$/g, '');
    if (!clean) return;
    set((prev) => {
      if (prev.scriptFolders.includes(clean)) return prev;
      const next = [...prev.scriptFolders, clean];
      saveFolders(next);
      return { scriptFolders: next };
    });
  },

  renameScriptFolder: (oldPath, newPath) => {
    const cleanOld = oldPath.trim().replace(/^\/+|\/+$/g, '');
    const cleanNew = newPath.trim().replace(/^\/+|\/+$/g, '');
    if (
      !cleanOld ||
      !cleanNew ||
      cleanOld === cleanNew ||
      cleanNew.startsWith(`${cleanOld}/`)
    ) {
      return;
    }
    set((prev) => {
      const nextMods: Record<string, string> = {};
      const prefix = `${cleanOld}/`;
      for (const [k, v] of Object.entries(prev.draftModules)) {
        if (k.startsWith(prefix)) {
          nextMods[`${cleanNew}/${k.slice(prefix.length)}`] = v;
        } else {
          nextMods[k] = v;
        }
      }
      const nextFoldersSet = new Set(
        prev.scriptFolders.map((f) => {
          if (f === cleanOld) return cleanNew;
          if (f.startsWith(prefix)) return `${cleanNew}/${f.slice(prefix.length)}`;
          return f;
        }),
      );
      nextFoldersSet.add(cleanNew);
      const nextFolders = Array.from(nextFoldersSet);
      saveFolders(nextFolders);
      const nextActive = prev.activeScriptModule.startsWith(prefix)
        ? `${cleanNew}/${prev.activeScriptModule.slice(prefix.length)}`
        : prev.activeScriptModule;
      const dirty = !modulesEqual(nextMods, prev.scripts?.modules ?? {});
      if (dirty) saveScriptDraft(prev.companyId, nextMods, nextActive);
      else clearScriptDraft(prev.companyId);
      return {
        draftModules: nextMods,
        scriptFolders: nextFolders,
        activeScriptModule: nextActive,
        scriptDirty: dirty,
      };
    });
  },

  deleteScriptFolder: (folderPath) => {
    const clean = folderPath.trim().replace(/^\/+|\/+$/g, '');
    if (!clean) return;
    set((prev) => {
      const prefix = `${clean}/`;
      const nextMods: Record<string, string> = {};
      for (const [k, v] of Object.entries(prev.draftModules)) {
        if (!k.startsWith(prefix)) {
          nextMods[k] = v;
        }
      }
      const nextFolders = prev.scriptFolders.filter((f) => f !== clean && !f.startsWith(prefix));
      saveFolders(nextFolders);
      const nextActive = prev.activeScriptModule.startsWith(prefix)
        ? (nextMods.main !== undefined ? 'main' : Object.keys(nextMods)[0] ?? 'main')
        : prev.activeScriptModule;
      const dirty = !modulesEqual(nextMods, prev.scripts?.modules ?? {});
      if (dirty) saveScriptDraft(prev.companyId, nextMods, nextActive);
      else clearScriptDraft(prev.companyId);
      return {
        draftModules: nextMods,
        scriptFolders: nextFolders,
        activeScriptModule: nextActive,
        scriptDirty: dirty,
      };
    });
  },

  appendConsoleLines: (lines) =>
    set((prev) => ({
      consoleHistory: [...prev.consoleHistory, ...lines].slice(-500),
    })),

  clearConsole: () => set({ consoleHistory: [] }),
  touchFocus: (patch) =>
    set((prev) => {
      const next = { ...prev.lastFocus };
      let changed = false;
      for (const [k, v] of Object.entries(patch) as Array<[keyof FocusState, string | undefined]>) {
        if (v && next[k] !== v) {
          next[k] = v;
          changed = true;
        }
      }
      return changed ? { lastFocus: next } : {};
    }),

  setCompanyId: (cid) => {
    set({ companyId: cid });
    void get().refreshState();
    void get().refreshScripts();
  },
  clearError: () => set({ lastError: null }),
}));
