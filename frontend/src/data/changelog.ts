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
    version: '2026.12.03-r2',
    date: '2026-12-03',
    title: '银行付费救援移动、飞船终点与加油修复、地价百倍与超额地税/征收、外置编辑器类型补全与文档校对',
    frontend: [
      '「我的工厂」筛选与排序下拉框统一替换为深色 SearchSelect 组件，并在工具栏下方新增超额地税、自动转贷与政府征收地块的醒目 UI 提示（央行面板同步展示）',
      '飞船面板修复航行中仅显示起点不显示终点的问题（展示「起点 → 终点」）；并在船内燃料不足时显示「银行救援」按钮（空船无需燃料移动，5 倍耗时）',
      '外部编辑器连接目录时自动同步生成/更新 meridian.d.ts（含 Game、Memory、RESOURCE_* 等全局类型）并在缺少时初始化 jsconfig.json，支持 VS Code 原生补全',
      '校对 API 文档中飞船维修消耗（repair_kit）及地面仓/空间站容量上限描述',
    ],
    api: [
      'ShipView 新增只读字段 destination（在途飞船目的地），并新增银行救援意图 RescueShip',
      'Company/SelfView 新增 land_tax_per_tick（每回合超额地税）与 tax_alerts（自动贷款/地块征收提醒）',
    ],
    backend: [
      '删除 RefuelShip 地面↔轨道站跨节点互补抽油，恢复仅从当前停靠点仓库加油，并修复不传数量时按可用库存尽力部分加注',
      '新增 RescueShip 银行付费救援移动：空船无需燃料按 base_ticks × 200 × cpi 付费给银行，耗时为常规航线的 5 倍',
      '一手地价参考基准提高 100 倍，并新增超额地税（单星超过 2 块地按每 tick 0.02% 征税，现金不足自动转母星贷款，逾期或额度不足则征收超额地块）',
      '下放小型飞船（ship_small）至 T3 通用机电装配厂（assembly_t3），简化燃料配方为 20 原油 10 回合产 40 燃料，并用实时原料成本锚封顶行星市政买单',
    ],
  },
  {
    version: '2026.12.03-r1',
    date: '2026-12-03',
    title: '工厂面板分层重构、副产物储量展示、外置编辑器持久化防覆盖与旧版残留清理',
    frontend: [
      '我的工厂重构为按地块分组卡片视图，建造类型选择器内联至空槽位操作行紧邻「建造」按钮，新增紧凑单行状态/类型/排序筛选及极简置顶、排序操作',
      '城市需求面板新增星球各类副产物（污水、垃圾、建筑废料）待消纳储量展示，支持点击直达物品详情',
      '外部编辑器支持 IndexedDB 目录句柄持久化与自动恢复监听；重连时优先读取本地已有 .js 文件，绝不覆盖本地最新修改，并增强原子保存容错',
      '飞船调度移除旧版「含航线油耗」仓库扣减残留；落地初始化界面适配手机端单列滚动，并更新初始化与地块面板乘数显示为新版 18 座设施体系',
      '清理 API 文档旧版「默认世界建筑与配方」静态表与失效的 disposal_cert 描述，同步更新新手引导建筑与配方',
    ],
    api: [
      '文档同步确认 planet.byproducts（污水 wastewater、垃圾 waste、建筑废料 const_scrap）只读字段用法',
    ],
    backend: [],
  },
  {
    version: '2026.12.02-r2',
    date: '2026-12-02',
    title: '三档倍速与性能优化、地面物流打通、飞船全移动防搁浅、人口转型与 T4 稳态繁荣度',
    frontend: [
      '后台管理新增「正常 (1秒)」「最快 (0ms)」「去前端最快」三档运行模式切换与实时状态显示',
      '星球详情、工厂/需求选择器、全局搜索及管理后台统一展示 T1–T5 等级标识',
    ],
    api: [
      '/api/sim/control 新增 headless 参数支持无前端广播与流水落盘的高速压测模式',
    ],
    backend: [
      '优化世界快照与 NPC 决策热路径：静态星图关系缓存、跳过 NPC 停机原因拼接、消除 belief_key 高频堆分配',
      '打通地面库存可卖量评估与纯经济飞船派单（站点卖价减去燃油运费为正即运货），移除 planned_build 建材 1.28x 出价死锁并改为按筹齐比例自动续期',
      '统一输入成本与产出估价的对称 6x 上限，交易所价格带改用 CPI 缩放后的目录重置价作锚',
      '支持星球地面与轨道站双向共享油池补油，并为所有飞船移动强制校验“可达有油节点”逃生油量不变量',
      '引入基于生存满足度的承载力人口转型模型与目标追踪繁荣度，使健康稳态自然达到 T4 且不因人口暴涨稀释工业',
    ],
  },
  {
    version: '2026.12.02-r1',
    date: '2026-12-02',
    title: '53 物品与 18 座分级工厂重构、T3+ 耐久维修、数据驱动政府需求与后台一体化',
    frontend: [
      'UI 操作失败改为简洁中文报错提示，操作成功在右上角弹出绿色提示',
      '飞船面板支持按当前位置记忆上次终点，并为每行货物新增一键装满 MAX 按钮',
      '原 /admin 独立页面合并至主页面「管理后台」窗口（5 个标签页，2 秒实时刷新，支持查看具体挂单与发放现金），/admin 重定向回主页面',
      'T3+ 工厂面板新增 T{tier} 等级、耐久度展示与「维修」按钮',
    ],
    api: [
      'Building 新增只读字段 tier、durability 与方法 building.repair()，统一消耗 repair_kit 维修',
      '公开榜单隐藏他人公司飞船数量；新增玩家重开公司接口',
    ],
    backend: [
      '物品全面重构为 T1–T5 共 53 种，工厂重构为 T1–T5 共 18 座通用名称设施 + 1 座地面仓库 warehouse，配方周期 10t 起步',
      'T3+ 工厂运行时消耗耐久度，耐久归零时触发故障惩罚（作废 / 延迟 +1t / 正常）',
      '政府收购改为数据驱动的 Lv.1–Lv.5 分级解锁清单（city_tiers），并产生 wastewater、waste、const_scrap 三类副产物',
    ],
  },
  {
    version: '2026.12.01-r1',
    date: '2026-12-01',
    title: '独立燃料舱、仓库库容体系、10x 建厂造价、卖地接口与外置编辑器同步',
    frontend: [
      '脚本 IDE 新增「外置编辑器」按钮，基于浏览器 File System Access API 导出 .js 模块并每 1.5 秒自动监听本地保存热重载',
      '舰队调度面板新增飞船独立燃料槽进度条与「加满燃料」按钮，航行中飞船在列表和详情页直接展示在途货物',
      '星际仓库面板新增空间站与星球地面库容占用/上限徽章；土地面板新增自有空闲地块「挂牌出售」与「撤回挂牌」按钮',
      '公司排行榜与详情改为隐藏他人公司飞船数量与构成；城市需求面板修复城市缺口统计口径（需求量 - 城市实购量）',
    ],
    api: [
      'Ship 新增只读字段 fuel、fuelCapacity 与方法 ship.refuel(amount?)（省略参数默认加满）；dispatch 改为扣除飞船独立燃料舱',
      'Plot 新增 plot.listForSale(price)、plot.cancelListing()，Game.map 新增 listLand(plotId, price)、cancelLandListing(plotId)',
      'Planet 新增 groundStorageUsed、groundStorageCapacity；Station 新增 storageUsed、storageCapacity',
    ],
    backend: [
      '修复交易所 ema_slow 低价位整数截断死锁，并新增城市采购价格弹性抑制与历史耗尽市政金库/卡死均价迁移恢复',
      '升级 NPC 决策大脑：基于真实需求缺口与空缺市场信号选配方，对长期滞销与缺料停工产线自动降权并支持自主加油',
      '央行授信额度改按名下地块、建筑建造成本、船队估值、库存与储蓄综合估值；建厂造价全面提升 10 倍，开局补给提升至 300 建材',
      '全星系仓储改按件数限容：枢纽站 ST:HUB 固定 5,000（取消 0.8% 仓租）、行星轨道站固定 10,000、星球地面每块地 10,000 且可建造仓库（warehouse，160 建材 + 80 钢材，+20,000 库容）',
    ],
  },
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
