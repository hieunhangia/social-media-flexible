export interface BadgeProps {
  children: string;
  variant?: "default" | "ok" | "warn" | "err";
  className?: string;
}

export function Badge({ children, variant = "default", className = "" }: BadgeProps) {
  const classes = ["badge", variant !== "default" ? variant : "", className]
    .filter(Boolean)
    .join(" ");
  return <span className={classes}>{children}</span>;
}
