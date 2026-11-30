import type { ComponentProps } from "react";
import { Button } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";

/**
 * Icon-only button. Always has an accessible label, shown as its tooltip;
 * `hint` adds detail (e.g. a keyboard shortcut) to the tooltip only.
 */
export function IconButton({
  label,
  hint,
  variant = "ghost",
  size = "icon",
  children,
  ...props
}: ComponentProps<typeof Button> & { label: string; hint?: string }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button variant={variant} size={size} aria-label={label} {...props}>
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent>
        {label}
        {hint && <span className="ml-1.5 opacity-60">{hint}</span>}
      </TooltipContent>
    </Tooltip>
  );
}
