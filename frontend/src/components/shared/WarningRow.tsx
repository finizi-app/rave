import type { ReactNode } from "react";

/** A lasting problem above a view's list: what is wrong, and the way to fix it. */
export function WarningRow({ icon, text, title, actions, testId }: { icon: ReactNode; text: string; title?: string; actions: ReactNode; testId: string }) {
  return (
    <div role="alert" className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-amber-500/30 bg-amber-500/10 px-3 py-2 text-sm" data-testid={testId} title={title}>
      <span className="shrink-0 text-amber-600 dark:text-amber-400" aria-hidden>
        {icon}
      </span>
      <span className="min-w-0 flex-1">{text}</span>
      {actions}
    </div>
  );
}

/** The class of a warning's action buttons. */
export const WARNING_ACTION = "shrink-0 font-medium text-amber-700 underline-offset-2 hover:underline dark:text-amber-300";
