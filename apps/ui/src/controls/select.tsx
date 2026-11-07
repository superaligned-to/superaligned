import type { KeyboardEvent, ReactElement } from "react";
import { useEffect, useId, useRef, useState } from "react";
import { cx } from "./cx.ts";

export type SelectOption<T extends string> = { value: T; label: string };

export type SelectProps<T extends string> = {
  label: string;
  hideLabel?: boolean;
  value: T;
  options: readonly SelectOption<T>[];
  onChange: (next: T) => void;
};

export function Select<T extends string>({ label, hideLabel, value, options, onChange }: SelectProps<T>): ReactElement {
  const id = useId();

  const root = useRef<HTMLDivElement>(null);

  const list = useRef<HTMLDivElement>(null);

  const [open, setOpen] = useState(false);

  const selected = Math.max(
    0,
    options.findIndex((o) => o.value === value),
  );

  const [active, setActive] = useState(selected);

  useEffect(() => {
    if (!open) {
      return;
    }

    list.current?.focus();

    const away = (event: PointerEvent): void => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) {
        setOpen(false);
      }
    };

    document.addEventListener("pointerdown", away);

    return () => document.removeEventListener("pointerdown", away);
  }, [open]);

  const choose = (index: number): void => {
    const option = options[index];

    setOpen(false);

    if (option && option.value !== value) {
      onChange(option.value);
    }
  };

  const toggle = (): void => {
    setActive(selected);
    setOpen((was) => !was);
  };

  const onListKey = (event: KeyboardEvent<HTMLDivElement>): void => {
    const last = options.length - 1;

    switch (event.key) {
      case "ArrowDown":
        setActive((i) => Math.min(last, i + 1));
        break;
      case "ArrowUp":
        setActive((i) => Math.max(0, i - 1));
        break;
      case "Home":
        setActive(0);
        break;
      case "End":
        setActive(last);
        break;
      case "Enter":
      case " ":
        choose(active);
        break;
      case "Escape":
        setOpen(false);
        break;
      case "Tab":
        setOpen(false);
        return;
      default:
        return;
    }

    event.preventDefault();
  };

  const current = options[selected];

  return (
    <div className="ui-select" ref={root}>
      <span id={`${id}-label`} className={hideLabel ? "ui-visually-hidden" : "ui-select__label"}>
        {label}
      </span>
      <button
        type="button"
        className="ui-select__button"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-labelledby={`${id}-label ${id}-value`}
        onClick={toggle}
        onKeyDown={(event) => {
          if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            event.preventDefault();
            setActive(selected);
            setOpen(true);
          }
        }}
      >
        <span id={`${id}-value`}>{current?.label ?? ""}</span>
        <i className="ui-select__chevron" aria-hidden="true" />
      </button>
      {open ? (
        <div
          ref={list}
          className="ui-select__list"
          role="listbox"
          tabIndex={-1}
          aria-labelledby={`${id}-label`}
          aria-activedescendant={`${id}-${active}`}
          onKeyDown={onListKey}
        >
          {options.map((option, index) => (
            // biome-ignore lint/a11y/useFocusableInteractive: aria-activedescendant listbox; focus stays on the list
            // biome-ignore lint/a11y/useKeyWithClickEvents: the list's onKeyDown handles keys for every option
            <div
              key={option.value}
              id={`${id}-${index}`}
              role="option"
              aria-selected={option.value === value}
              className={cx("ui-select__option", index === active && "ui-select__option--active")}
              onPointerEnter={() => setActive(index)}
              onClick={() => choose(index)}
            >
              {option.label}
            </div>
          ))}
        </div>
      ) : null}
    </div>
  );
}
