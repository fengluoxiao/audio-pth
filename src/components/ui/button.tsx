import * as React from "react";
import { cn } from "@/lib/utils";

type ButtonProps = React.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: "default" | "secondary" | "ghost" | "destructive";
  size?: "default" | "sm" | "icon";
};

export function Button({ className, variant = "default", size = "default", ...props }: ButtonProps) {
  return (
    <button
      className={cn(
        "glass-button inline-flex items-center justify-center gap-2 rounded-md border text-sm font-medium transition-colors focus:outline-none focus:ring-2 focus:ring-sky-400 disabled:pointer-events-none disabled:opacity-50",
        variant === "default" && "border-sky-600 bg-sky-600 text-white hover:bg-sky-500",
        variant === "secondary" && "border-white/70 bg-white/58 text-slate-800 hover:bg-white/78",
        variant === "ghost" && "border-transparent bg-transparent text-slate-700 hover:bg-white/45",
        variant === "destructive" && "border-red-500 bg-red-500 text-white hover:bg-red-400",
        size === "default" && "h-10 px-4",
        size === "sm" && "h-8 px-3 text-xs",
        size === "icon" && "h-9 w-9",
        className,
      )}
      {...props}
    />
  );
}
