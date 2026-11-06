import { type InputHTMLAttributes, type ReactElement, useId } from "react";

export type TextFieldType = "text" | "email" | "password" | "search" | "tel" | "url" | "number";

export type TextFieldProps = Omit<InputHTMLAttributes<HTMLInputElement>, "onChange" | "value" | "type"> & {
  label: string;
  hideLabel?: boolean;
  value: string;
  type?: TextFieldType;
  onChange: (next: string) => void;
};

export const TextField = ({
  label,
  hideLabel,
  value,
  onChange,
  type = "text",
  id: suppliedId,
  title,
  ...rest
}: TextFieldProps): ReactElement => {
  const generatedId = useId();

  const id = suppliedId ?? generatedId;

  return (
    <div className="ui-field" data-ui-tip={title}>
      <label htmlFor={id} className={hideLabel ? "ui-visually-hidden" : undefined}>
        {label}
      </label>
      <input id={id} type={type} value={value} onChange={(e) => onChange(e.target.value)} {...rest} />
    </div>
  );
};
