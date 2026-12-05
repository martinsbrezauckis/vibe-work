/**
 * One pick-one selector for Settings and composer pickers: compact trigger, caret and a
 * viewport-bound menu. A containing popover owns its menu so both share the top layer.
 * Depends on React, ReactDOM and Icon; callers own values and side effects.
 * Keyboard arrows/Home/End move, Enter/Space pick, Escape closes and restores trigger focus.
 * Names and descriptions remain accessible without native tooltips, which can stay painted over an open menu.
 * `align="end"` lines a wider menu up with the trigger's right edge (a trigger at the end of a Settings row).
 * An option's label stays on one line inside its row (the menu is as wide as its widest row, up to the window).
 * An option's accessible name is its visible label alone; its description line is its accessible description,
 * so "Click <label>" in voice control and screen readers find the option by what it shows.
 */
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Icon, type IconName } from "./Icon";

/** A value and its optional contextual description, icon or permission dot. */
export interface SelectorOption<T extends string> {
  value: T;
  label: string;
  description?: string;
  tooltip?: string;
  icon?: IconName;
  tone?: "neutral" | "allowed" | "never";
  disabled?: boolean;
  /** Stable access-mode selector hook for native and Debug API regression drivers. */
  dataMode?: string;
  /** Stable option hook for real-input setup and regression drivers. */
  testId?: string;
}

/** Shared selector; the selected value remains controlled by its caller. */
export function Selector<T extends string>({
  label,
  value,
  valueLabel,
  options,
  onChange,
  onOpen,
  onClose,
  emptyLabel = "No choices available.",
  disabled = false,
  title,
  compact = false,
  includeValueInName = false,
  dataChip,
  ariaDescription,
  testId,
  itemId,
  hint,
  align = "start",
  horizontalBoundary,
}: {
  label: string;
  value: T;
  /** The remembered selection's label while that value is absent from the available options. */
  valueLabel?: string;
  options: readonly SelectorOption<T>[];
  /** The trust bit comes from the option's own native click, never the trigger. */
  onChange: (value: T, trustedClick: boolean) => void;
  onOpen?: () => void;
  onClose?: () => void;
  emptyLabel?: string;
  disabled?: boolean;
  title?: string;
  compact?: boolean;
  /** Include the visible current value in the trigger's name; keep the listbox label stable. */
  includeValueInName?: boolean;
  dataChip?: string;
  /** Optional selected-state wording in addition to the visible value description. */
  ariaDescription?: string;
  testId: string;
  itemId?: string;
  /** Passive guidance beside the choices, such as where their default is set. */
  hint?: string;
  /** Which trigger edge a menu wider than the trigger lines up with. */
  align?: "start" | "end";
  /** Optional ancestor selector for a column that the portalled menu must stay inside. */
  horizontalBoundary?: string;
}) {
  const id = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [menuHost, setMenuHost] = useState<Element | null>(null);
  const previousOpen = useRef(false);
  const [activeValue, setActiveValue] = useState<T | null>(null);
  const [position, setPosition] = useState({
    top: 0,
    left: 0,
    minWidth: 0,
    width: undefined as number | undefined,
    maxHeight: 280,
  });
  const selectedIndex = options.findIndex((option) => option.value === value);
  const selected = options[selectedIndex];
  const visibleLabel = selected?.label ?? valueLabel ?? value;
  const optionKeys = JSON.stringify(options.map((option) => [option.value, option.disabled]));
  const enabled = options.flatMap((option, i) => (option.disabled ? [] : [i]));
  const activeIndex = options.findIndex(
    (option) => option.value === activeValue && !option.disabled,
  );
  const index = activeIndex < 0 ? (enabled[0] ?? -1) : activeIndex;
  const close = (focus = true) => {
    setOpen(false);
    onClose?.();
    if (focus) trigger.current?.focus();
  };
  // Disabled is a render constraint. Adjust the local state before rendering children so an
  // enabled trigger cannot resurrect a menu that was hidden during a busy/blocked transition.
  if (disabled && open) setOpen(false);
  useEffect(() => {
    if (disabled && previousOpen.current) onClose?.();
    previousOpen.current = open;
  }, [disabled, open, onClose]);
  useEffect(() => {
    if (!open || disabled) return;
    const dialog = trigger.current?.closest('[role="dialog"][aria-modal="true"]');
    if (!dialog) return;
    const owned = dialog.getAttribute("aria-owns")?.split(/\s+/).filter(Boolean) ?? [];
    dialog.setAttribute("aria-owns", [...new Set([...owned, id])].join(" "));
    return () => {
      const remaining =
        dialog
          .getAttribute("aria-owns")
          ?.split(/\s+/)
          .filter((value) => value && value !== id) ?? [];
      if (remaining.length > 0) dialog.setAttribute("aria-owns", remaining.join(" "));
      else dialog.removeAttribute("aria-owns");
    };
  }, [disabled, id, open]);
  useLayoutEffect(() => {
    if (!open) return;
    const boundary =
      horizontalBoundary === undefined
        ? null
        : (trigger.current?.closest(horizontalBoundary) ?? null);
    const measure = () => {
      const bounds = trigger.current?.getBoundingClientRect();
      if (!bounds) return;
      const inset = 8;
      const zoom = boundary === null ? 1 : Number(document.documentElement.style.zoom) || 1;
      const viewportRight = window.innerWidth / zoom - inset;
      const column = boundary?.getBoundingClientRect();
      const columnLeft = Math.max(inset, (column?.left ?? 0) / zoom + inset);
      const columnRight = Math.min(viewportRight, (column?.right ?? 0) / zoom - inset);
      const bounded = columnRight > columnLeft;
      const left = bounded ? columnLeft : inset;
      const right = bounded ? columnRight : viewportRight;
      const footerTop =
        (document.querySelector(".statusbar")?.getBoundingClientRect().top ?? 0) / zoom;
      const viewportHeight = window.innerHeight / zoom;
      const bottom = footerTop > 0 ? Math.min(viewportHeight, footerTop) : viewportHeight;
      const dropdown = menu.current;
      // A column can grow while the menu is open. Measure its natural width without the old cap.
      const priorWidth = dropdown?.style.width ?? "";
      const priorMinWidth = dropdown?.style.minWidth ?? "";
      if (bounded && dropdown !== null) {
        dropdown.style.width = "max-content";
        dropdown.style.minWidth = "0";
      }
      const preferredWidth = Math.max(
        bounds.width / zoom,
        dropdown?.offsetWidth ?? 0,
        Math.ceil((dropdown?.getBoundingClientRect().width ?? 0) / zoom),
      );
      const width = Math.min(preferredWidth, right - left);
      if (bounded && dropdown !== null) dropdown.style.width = `${String(width)}px`;
      const height = Math.min(dropdown?.scrollHeight || 280, 280, bottom - 2 * inset);
      if (bounded && dropdown !== null) {
        dropdown.style.width = priorWidth;
        dropdown.style.minWidth = priorMinWidth;
      }
      const triggerTop = bounds.top / zoom;
      const triggerBottom = bounds.bottom / zoom;
      const below = bottom - triggerBottom - inset;
      const above = triggerTop - inset;
      const up = below < height && above > below;
      const maxHeight = Math.max(40, Math.min(280, bottom - 2 * inset, up ? above - 4 : below - 4));
      const preferredTop = up ? triggerTop - Math.min(height, maxHeight) - 4 : triggerBottom + 4;
      setPosition({
        top: Math.max(inset, Math.min(preferredTop, bottom - Math.min(height, maxHeight) - inset)),
        left: Math.max(
          left,
          Math.min(
            align === "end" ? bounds.right / zoom - width : bounds.left / zoom,
            right - width,
          ),
        ),
        minWidth: Math.min(bounds.width / zoom, right - left),
        width,
        maxHeight,
      });
    };
    measure();
    const observer =
      boundary === null || typeof ResizeObserver === "undefined"
        ? null
        : new ResizeObserver(measure);
    if (boundary !== null) observer?.observe(boundary);
    window.addEventListener("resize", measure);
    window.addEventListener("scroll", measure, true);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", measure);
      window.removeEventListener("scroll", measure, true);
    };
  }, [open, options.length, align, horizontalBoundary]);
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (
        event.target instanceof Node &&
        !trigger.current?.contains(event.target) &&
        !menu.current?.contains(event.target)
      ) {
        setOpen(false);
        onClose?.();
      }
    };
    document.addEventListener("pointerdown", outside);
    return () => {
      document.removeEventListener("pointerdown", outside);
    };
  }, [open, onClose]);
  useEffect(() => {
    if (open) {
      const option = menu.current?.querySelector<HTMLButtonElement>(
        `[data-index="${String(index)}"]`,
      );
      (option ?? menu.current)?.focus();
    }
  }, [open, index, optionKeys]);
  const show = () => {
    if (disabled) return;
    setMenuHost(trigger.current?.closest("[popover]") ?? document.body);
    onOpen?.();
    setActiveValue(
      (selected?.disabled ? undefined : selected?.value) ??
        options[enabled[0] ?? -1]?.value ??
        null,
    );
    setOpen(true);
  };
  return (
    <span className="ui-selector" data-compact={compact}>
      <button
        ref={trigger}
        id={`${id}-trigger`}
        type="button"
        value={value}
        className="ui-selector-trigger"
        role="combobox"
        data-chip={dataChip}
        data-testid={testId}
        data-item-id={itemId}
        aria-label={includeValueInName ? `${label}: ${visibleLabel}` : label}
        aria-description={ariaDescription}
        aria-describedby={`${id}-value${title === undefined ? "" : ` ${id}-hint`}`}
        aria-haspopup="listbox"
        aria-expanded={open && !disabled}
        aria-controls={open && !disabled ? id : undefined}
        disabled={disabled}
        onClick={() => {
          if (open) close();
          else show();
        }}
        onKeyDown={(event) => {
          if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
            event.preventDefault();
            show();
            if (event.key === "Home") setActiveValue(options[enabled[0] ?? -1]?.value ?? null);
            if (event.key === "End")
              setActiveValue(options[enabled[enabled.length - 1] ?? -1]?.value ?? null);
          }
        }}
      >
        {selected?.icon && <Icon name={selected.icon} size={14} />}
        {selected?.tone && (
          <span className="ui-selector-dot" data-tone={selected.tone} aria-hidden="true" />
        )}
        <span id={`${id}-value`} className="ui-selector-text">
          {visibleLabel}
        </span>
        <Icon name="chevron-down" size={12} />
      </button>
      {title !== undefined && (
        <span id={`${id}-hint`} className="sr">
          {title}
        </span>
      )}
      {open &&
        !disabled &&
        createPortal(
          <div
            data-testid={`${testId}.menu`}
            data-item-id={itemId}
            ref={menu}
            id={id}
            data-selector-trigger={`${id}-trigger`}
            role="listbox"
            tabIndex={-1}
            aria-label={label}
            className="ui-selector-menu"
            style={position}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                close();
              } else if (event.key === "Tab") close();
              else if (
                enabled.length > 0 &&
                ["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)
              ) {
                event.preventDefault();
                const next =
                  event.key === "Home"
                    ? 0
                    : event.key === "End"
                      ? enabled.length - 1
                      : (enabled.indexOf(index) +
                          (event.key === "ArrowDown" ? 1 : enabled.length - 1)) %
                        enabled.length;
                setActiveValue(options[enabled[next] ?? -1]?.value ?? null);
              }
            }}
          >
            {options.length === 0 && (
              <p className="ui-selector-empty" role="status">
                {emptyLabel}
              </p>
            )}
            {options.map((option, i) => (
              <button
                key={option.value}
                type="button"
                value={option.value}
                role="option"
                aria-description={option.tooltip}
                aria-selected={option.value === value}
                disabled={option.disabled}
                tabIndex={i === index ? 0 : -1}
                data-index={i}
                data-mode={option.dataMode}
                data-testid={option.testId ?? `${testId}.option`}
                data-item-id={
                  itemId === undefined
                    ? option.value || "default"
                    : `${itemId}:${option.value || "default"}`
                }
                className="ui-selector-option"
                aria-labelledby={`${id}-option-${String(i)}`}
                aria-describedby={
                  option.description ? `${id}-option-${String(i)}-description` : undefined
                }
                onClick={(event) => {
                  onChange(option.value, event.nativeEvent.isTrusted);
                  close();
                }}
              >
                {option.icon && <Icon name={option.icon} size={14} />}
                {option.tone && (
                  <span className="ui-selector-dot" data-tone={option.tone} aria-hidden="true" />
                )}
                <span>
                  <span
                    id={`${id}-option-${String(i)}`}
                    className="ui-selector-text"
                    style={horizontalBoundary === undefined ? undefined : { whiteSpace: "normal" }}
                  >
                    {option.label}
                  </span>
                  {option.description && (
                    <span
                      id={`${id}-option-${String(i)}-description`}
                      className="ui-selector-description"
                    >
                      {option.description}
                    </span>
                  )}
                </span>
                {option.value === value && <Icon name="check" size={14} />}
              </button>
            ))}
            {hint && <p className="ui-selector-empty">{hint}</p>}
          </div>,
          menuHost ?? document.body,
        )}
    </span>
  );
}
