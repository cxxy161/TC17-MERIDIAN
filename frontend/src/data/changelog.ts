export interface ChangelogEntry {
  version: string;
  date: string;
  title: string;
  frontend: string[];
  api: string[];
  backend: string[];
}

export const CHANGELOG_ENTRIES: ChangelogEntry[] = [
  {
    version: '2026.11.29-r4',
    date: '2026-11-29',
    title: '5 级分层需求、10x 需求基准、产线毛利梯度重标定与阶梯增长',
    frontend: [
      '更新日志同步 5 级分层需求与产线数值重标定说明',
    ],
    api: [],
    backend: [
      '启用 5 级城市消费分层（每级至多 2 种：T1 净水/口粮 → T2 电力/氧气 → T3 消纳/饮料 → T4 衣物/日用 → T5 建材），并按 10x 需求基准与对应市政财政规模对齐',
      '保持现有物品、建筑与原料结构不变，重标定参考价、配方周期与单次产出：压缩上游发电/采水/采矿暴利，提升制氧、口粮、饮料、衣物、日用五金及船厂等中下游产线毛利与吞吐',
      '城市改为“阶梯满足增长”机制（长期满足 >= 45% 即可温饱正增长、>= 75% 加速繁荣、仅 < 28% 才萎缩），同时把无缓冲追价步长放宽至 +18%/tick',
    ],
  },
  {
    version: '2026.11.29-r3',
    date: '2026-11-29',
    title: '城市买单死锁修复、需求与市政预算提振及人口恢复',
    frontend: [
      '更新日志同步本版本需求与城市恢复热修说明（登录后自动弹窗提示）',
    ],
    api: [
      'API 文档补充 Game.market.quote 完整盘口（bids / asks）、Game.deployShip、ship.pack() 及 Game.cpu 时间桶字段说明',
    ],
    backend: [
      '修复无缓冲储备时城市买单出价被 calm_anchor 死锁在慢均线 1.35 倍的问题，并增加 prev_bids 向下松弛衰减，防止单向棘轮永久锁高价',
      '将城市消费需求基数上调至 3x，市政人均产出与财政预算兜底上调至 5x，避免供需挤压并恢复健康吃单',
      '缩短繁荣度窗口并加快人口恢复增速，同时在加载历史低迷存档时将跌破 0.68 的星球繁荣度温和复位至 0.68 起步线',
    ],
  },
  {
    version: '2026.11.29-r2',
    date: '2026-11-29',
    title: '经济与城市缓冲机制、货船双向流转、编辑器体验与报错定位升级',
    frontend: [
      '仓储面板对 ship_small/medium/large 新增「部署启用」按钮，舰队面板新增「封存进仓（可出售）」按钮（要求空舱且满耐久）',
      '代码编辑器重构语法高亮配色（告别大面积标红），修复变量补全重复出现两次、回车/点击空白行缩进归零的问题',
      '盘口点击「吃单 / 全吃」新增即时反馈提示，并配合后端稳定星球买单 order_id 解决吃星球买单失败',
      '个人设置页新增「显示 / 引导 / 更新日志」入口，推送新版本后自动弹出更新日志悬浮窗',
    ],
    api: [
      'Game.market.quote(stationId, resourceType) 新增完整盘口订单明细 bids / asks（含 id / ownerId / price / amount / totalAmount / created），兼容原有汇总字段',
      '新增货船双向操作接口与沙盒 API：Game.deployShip(location, shipType, qty)、ship.pack()（对应后端 DeployShip / PackShip Intent）',
      'QuickJS 模块编译接入真实模块文件名与零偏移行号，脚本报错堆栈精确显示模块名与行号列号（如 main.js:42:13）',
    ],
    backend: [
      '修复轨道站囤积电力/排污凭证问题：撤单、逐出退回与启动迁移统一归还星球地面库存，并禁止瞬时物品装船与枢纽站挂单',
      '新增行星战略物资囤积缓冲（city_stock）：低价补库、高价期优先消耗储备不追高，结合慢均线与预算重分配防止炒价暴涨千倍及人口锁死',
      'place_planet_demands 原地复用星球买单 order_id；修复 NPC 停产、缺电与基础生存品断供偏差，提升城市低保与人口恢复韧性',
    ],
  },
  {
    version: '2026.11.29-r1',
    date: '2026-11-29',
    title: 'CPU 缓存桶、UI 缩放、下拉列表与竖屏适配优化',
    frontend: [
      '修复物品下拉选择器无法滚动及首行/前几项不渲染问题',
      '个人设置新增按设备独立保存的「UI 界面缩放比例」（75% ~ 140%）',
      '修复竖屏模式顶部「回合 / 物价指数 / 现金」指标显示；桌面横屏恢复紧凑窗口右上角操作按钮',
    ],
    api: [
      'PlayerRunOutput、ScriptsResp、ConsoleEvalResp 与 Game.cpu 暴露 cpu_bucket_ms / cpu_bucket_limit_ms（tickLimit / bucket / bucketLimit）',
    ],
    backend: [
      '沙盒新增 5x CPU 耗时缓存桶（上限为每 tick 配额的 5 倍），支持突发透支并在空闲回合自动回充',
      '管理后台「设施产线」同步展示与玩家端一致的具体停产原因（stall_reason）',
    ],
  },
];

export const LATEST_CHANGELOG_VERSION = CHANGELOG_ENTRIES[0].version;

const SEEN_STORAGE_KEY = 'meridian.last_seen_changelog.v1';

export function getLastSeenChangelogVersion(): string | null {
  if (typeof window === 'undefined') return null;
  try {
    return window.localStorage.getItem(SEEN_STORAGE_KEY);
  } catch {
    return null;
  }
}

export function markChangelogSeen(version: string = LATEST_CHANGELOG_VERSION): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(SEEN_STORAGE_KEY, version);
  } catch {
    /* ignore storage errors */
  }
}
