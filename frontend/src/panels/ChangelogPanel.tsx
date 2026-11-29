import React, { useEffect } from 'react';
import { Sparkles, CheckCircle2 } from 'lucide-react';
import type { PaneProps } from '../layout/paneRegistry';
import {
  CHANGELOG_ENTRIES,
  LATEST_CHANGELOG_VERSION,
  markChangelogSeen,
} from '../data/changelog';

export const ChangelogPanel: React.FC<PaneProps> = () => {
  useEffect(() => {
    markChangelogSeen(LATEST_CHANGELOG_VERSION);
  }, []);

  return (
    <div className="h-full flex flex-col bg-[#1e242d] text-slate-200 overflow-hidden">
      <div className="px-3 py-2 border-b border-sky-500/15 bg-[#232a36] flex items-center justify-between gap-2 shrink-0">
        <div className="flex items-center gap-1.5 min-w-0">
          <Sparkles className="w-3.5 h-3.5 text-sky-400 shrink-0" />
          <span className="text-[11px] font-semibold text-slate-100 truncate">
            更新日志与版本历史
          </span>
        </div>
        <span className="mono text-[10px] px-1.5 py-0.5 rounded-[2px] bg-sky-500/20 border border-sky-400/40 text-sky-200 shrink-0">
          最新 {LATEST_CHANGELOG_VERSION}
        </span>
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto p-3 space-y-3">
        {CHANGELOG_ENTRIES.map((entry, idx) => {
          const isLatest = idx === 0;
          return (
            <section
              key={entry.version}
              className={`rounded-[3px] border p-2.5 space-y-2 ${
                isLatest
                  ? 'border-sky-400/45 bg-[#232c39]'
                  : 'border-slate-700/70 bg-[#1a2028]'
              }`}
            >
              <div className="flex items-center justify-between gap-2 border-b border-slate-700/60 pb-1.5">
                <div className="flex items-center gap-2 min-w-0">
                  <span className="mono text-[11px] font-semibold text-sky-300 shrink-0">
                    v{entry.version}
                  </span>
                  <span className="text-[11px] font-medium text-slate-100 truncate">
                    {entry.title}
                  </span>
                </div>
                <span className="mono text-[10px] text-slate-400 shrink-0">{entry.date}</span>
              </div>

              {entry.frontend.length > 0 && (
                <div className="space-y-1">
                  <div className="text-[10px] font-semibold text-emerald-300">前端修复与体验</div>
                  <ul className="list-disc pl-4 space-y-0.5 text-[11px] text-slate-300 leading-relaxed">
                    {entry.frontend.map((item, i) => (
                      <li key={i}>{item}</li>
                    ))}
                  </ul>
                </div>
              )}

              {entry.api.length > 0 && (
                <div className="space-y-1">
                  <div className="text-[10px] font-semibold text-sky-300">API 与脚本能力变更</div>
                  <ul className="list-disc pl-4 space-y-0.5 text-[11px] text-slate-300 leading-relaxed">
                    {entry.api.map((item, i) => (
                      <li key={i}>{item}</li>
                    ))}
                  </ul>
                </div>
              )}

              {entry.backend.length > 0 && (
                <div className="space-y-1">
                  <div className="text-[10px] font-semibold text-amber-300">后端与经济机制修复</div>
                  <ul className="list-disc pl-4 space-y-0.5 text-[11px] text-slate-300 leading-relaxed">
                    {entry.backend.map((item, i) => (
                      <li key={i}>{item}</li>
                    ))}
                  </ul>
                </div>
              )}
            </section>
          );
        })}
      </div>

      <div className="px-3 py-1.5 border-t border-slate-800 bg-[#1a2028] flex items-center justify-between text-[10px] text-slate-400 shrink-0">
        <span>随时可在「个人设置 → 显示 / 帮助」重新打开更新历史与新手引导</span>
        <span className="inline-flex items-center gap-1 text-emerald-300">
          <CheckCircle2 className="w-3 h-3" />
          已标记已读
        </span>
      </div>
    </div>
  );
};
