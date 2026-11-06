import type { ReactElement } from "react";

export type SwitchProps = {
  label: string;
  hideLabel?: boolean;
  checked: boolean;
  disabled?: boolean;
  onChange: (next: boolean) => void;
};

export const Switch = ({ label, hideLabel, checked, disabled, onChange }: SwitchProps): ReactElement => (
  <button
    type="button"
    role="switch"
    className="ui-switch"
    aria-checked={checked}
    disabled={disabled}
    onClick={(event) => {
      event.currentTarget.dataset.uiMotion = event.detail === 0 ? "instant" : "pointer";
      onChange(!checked);
    }}
  >
    <i />
    <span className={hideLabel ? "ui-visually-hidden" : undefined}>{label}</span>
  </button>
);
