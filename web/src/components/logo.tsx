import { cn } from "@/lib/utils";

export function Logo({ className }: { className?: string }) {
  return (
    <span className={cn("flex items-center gap-2 font-heading font-semibold tracking-tight", className)}>
      <img src="/icon.svg" alt="" className="size-6 rounded-md" />
      Whitebox
    </span>
  );
}
