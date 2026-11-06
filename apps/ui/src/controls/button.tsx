import type { ButtonHTMLAttributes, ReactElement, ReactNode } from "react";
import { cx } from "./cx.ts";

export type ButtonProps = Omit<ButtonHTMLAttributes<HTMLButtonElement>, "children"> & {
  variant?: "primary" | "ghost";
  size?: "md" | "sm";
  children: ReactNode;
};

export const Button = ({
  variant = "primary",
  size = "md",
  title,
  children,
  className,
  type = "button",
  ...rest
}: ButtonProps): ReactElement => (
  <button
    type={type}
    className={cx("ui-btn", variant === "ghost" && "ui-btn--ghost", size === "sm" && "ui-btn--sm", className)}
    data-ui-tip={title}
    {...rest}
  >
    {children}
  </button>
);
