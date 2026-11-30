import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

/** Label/value rows: the one layout for read-only facts (camera details, stats). */
export function PropertyList({ items, className }: { items: { label: string; value: ReactNode }[]; className?: string }) {
  return (
    <dl className={cn("grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-sm", className)}>
      {items.map((it) => (
        <div key={it.label} className="contents">
          <dt className="text-muted-foreground">{it.label}</dt>
          <dd className="truncate text-right font-medium tabular-nums">{it.value}</dd>
        </div>
      ))}
    </dl>
  );
}
