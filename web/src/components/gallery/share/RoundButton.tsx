import { Show, splitProps, type JSX } from "solid-js";

interface Own {
  /** What it does, for screen readers and as the tooltip: the button itself shows only its icon. */
  label: string;
  tone?: "accent" | "danger" | "good";
  /** Shows the icon as switched on. */
  on?: boolean;
}

/** An icon in a circle: the one kind of button on the shared-album screens. With `href` it is a link. */
export function RoundButton(props: Own & { href?: string; children: JSX.Element } & Omit<JSX.ButtonHTMLAttributes<HTMLButtonElement>, "class">) {
  const [own, rest] = splitProps(props, ["label", "tone", "on", "href", "children"]);
  const look = () => `gb${own.tone ? ` gb--${own.tone}` : ""}${own.on ? " gb--on" : ""}`;
  return (
    <Show
      when={own.href}
      fallback={
        <button type="button" class={look()} aria-label={own.label} title={own.label} {...rest}>
          {own.children}
        </button>
      }
    >
      <a class={look()} href={own.href} target="_blank" rel="noopener noreferrer" aria-label={own.label} title={own.label}>
        {own.children}
      </a>
    </Show>
  );
}

/** A fact as an icon and a few characters; the whole sentence is for screen readers and the tooltip. */
export function Stat(props: { icon: JSX.Element; short?: JSX.Element; text: string }) {
  return (
    <span class="sl-stat" title={props.text}>
      {props.icon}
      <Show when={props.short !== undefined}>
        <b aria-hidden="true">{props.short}</b>
      </Show>
      <span class="gs-sr">{props.text}</span>
    </span>
  );
}
