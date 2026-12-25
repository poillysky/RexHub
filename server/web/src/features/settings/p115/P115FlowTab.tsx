'use client';

import { ArrowDown, Cloud, HardDrive } from 'lucide-react';
import type { ReactNode } from 'react';
import { cn } from '@/lib/utils';
import { formatBytes } from './format';
import type { P115PanelState } from './useP115Panel';

type Tone = 'scan' | 'cloud' | 'local' | 'check' | 'done';

function Node({
  tone,
  title,
  sub,
}: {
  tone: Tone;
  title: string;
  sub?: string;
}) {
  return (
    <div className={cn('p115-flow__node', `is-${tone}`)}>
      <span className="p115-flow__dot" aria-hidden />
      <span className="p115-flow__body">
        <span className="p115-flow__title allow-select">{title}</span>
        {sub ? <span className="p115-flow__sub allow-select">{sub}</span> : null}
      </span>
    </div>
  );
}

function Link({ label }: { label?: string }) {
  return (
    <div className="p115-flow__link" aria-hidden>
      <ArrowDown size={13} strokeWidth={2.2} />
      {label ? <span>{label}</span> : null}
    </div>
  );
}

function Lane({
  kind,
  icon,
  title,
  note,
  steps,
}: {
  kind: 'cloud' | 'local';
  icon: ReactNode;
  title: string;
  note: string;
  steps: Array<{ title: string; sub?: string }>;
}) {
  return (
    <div className={cn('p115-flow__lane', `is-${kind}`)}>
      <p className="p115-flow__lane-head">
        <span className="p115-flow__lane-icon" aria-hidden>
          {icon}
        </span>
        {title}
      </p>
      <p className="p115-flow__lane-note allow-select">{note}</p>
      {steps.map((step, idx) => (
        <div key={step.title}>
          {idx > 0 ? <Link /> : null}
          <Node tone={kind} title={step.title} sub={step.sub} />
        </div>
      ))}
    </div>
  );
}

export function P115FlowTab({ p }: { p: P115PanelState }) {
  const status = p.extractStatus;
  const current = status?.current ?? null;
  const counts = status?.counts;
  const running = Boolean(status?.running);
  const percent = Math.max(0, Math.min(100, Number(current?.percent) || 0));

  return (
    <div className="p115-flow">
      <section className="p115-console__block">
        <p className="settings-group-label">当前状态</p>
        <div className={cn('p115-flow__live', running ? 'is-run' : 'is-idle')}>
          <p className="p115-flow__live-title allow-select">
            {running ? current?.name || '准备中…' : '队列未运行'}
          </p>
          <p className="p115-flow__live-sub allow-select">
            {running
              ? `${current?.stage || '处理中'}${current?.size ? `（${formatBytes(current.size)}）` : ''}`
              : '在「解压」页签点击开始解压后调度'}
          </p>
          {running && current ? (
            <div className="p115-flow__bar" aria-hidden>
              <span style={{ width: `${percent}%` }} />
            </div>
          ) : null}
          <p className="p115-flow__live-meta allow-select">
            {counts && counts.total > 0
              ? `共 ${counts.total} 个，完成 ${counts.done}，失败 ${counts.failed}，待重试 ${counts.waiting}`
              : '当前没有排队的压缩包'}
          </p>
        </div>
      </section>

      <section className="p115-console__block">
        <p className="settings-group-label">解压流程</p>
        <div className="p115-flow__canvas">
          <Node
            tone="scan"
            title="扫描解压目录"
            sub="第一层 zip / rar / 7z；优先用文件名【密码:xxx】，否则按候选密码顺序尝试"
          />
          <Link />
          <Node
            tone="check"
            title="分拣"
            sub="分卷包跳过；超过 20GB 或账号非会员直接转本地"
          />
          <Link label="云端与本地双通道并行" />

          <div className="p115-flow__lanes">
            <Lane
              kind="cloud"
              icon={<Cloud size={13} strokeWidth={2.2} />}
              title="云端解压"
              note="云端串行推进一步，等待时先处理其他云端任务"
              steps={[
                {
                  title: '推送预解析',
                  sub: '未就绪则登记下次复查时间并交给队列',
                },
                {
                  title: '提交解压并跟踪进度',
                  sub: '密码错误自动换下一个候选密码',
                },
                {
                  title: '完成后核对产物',
                  sub: '产物偏小或异常时交本地通道重解',
                },
              ]}
            />
            <Lane
              kind="local"
              icon={<HardDrive size={13} strokeWidth={2.2} />}
              title="本地兜底"
              note="本地独立执行，不阻塞后续云端解压任务"
              steps={[
                {
                  title: '下载原压缩包',
                  sub: '按候选密码顺序逐个尝试解压',
                },
                {
                  title: '上传回同级目录',
                  sub: '保持与原包同级的同名文件夹',
                },
              ]}
            />
          </div>

          <Link />
          <Node
            tone="done"
            title="核对达标后删除原包"
            sub="核对不通过保留原压缩包，可重试"
          />
        </div>
      </section>
    </div>
  );
}
