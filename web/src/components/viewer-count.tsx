import { Eye } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import type { ViewerCounts } from "@/realtime/camera-session";

// How many streams the camera is serving right now (this one included), shown
// beside the Live badge. The camera pushes changes, so it stays current.
export function ViewerCount({ viewers, className }: { viewers: ViewerCounts; className?: string }) {
  const total = viewers.live + viewers.playback;
  const detail = [
    `${viewers.live} watching live`,
    viewers.playback > 0 ? `${viewers.playback} watching a recording` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Badge
          variant="outline"
          className={cn("gap-1 tabular-nums", className)}
          aria-label={`${total} ${total === 1 ? "stream" : "streams"}: ${detail}`}
        >
          <Eye className="size-3.5" aria-hidden />
          {total}
        </Badge>
      </TooltipTrigger>
      <TooltipContent>{detail}</TooltipContent>
    </Tooltip>
  );
}
