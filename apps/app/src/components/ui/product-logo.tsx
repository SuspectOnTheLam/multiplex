import { cn } from "@bb/shared-ui/lib/utils";
import productLogoUrl from "../../../../../assets/multiplex-logo.svg";

export function ProductLogo({ className = "size-4" }: { className?: string }) {
  return (
    <img
      src={productLogoUrl}
      alt=""
      aria-hidden="true"
      className={cn(className, "object-contain dark:invert")}
    />
  );
}
