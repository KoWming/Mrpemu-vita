import { Image, View } from "@pocketjs/framework/components";
import type { ThemeId } from "./theme.ts";

export type UiIconKind =
  | "dock-grid"
  | "dock-store"
  | "dock-gear"
  | "ico-back"
  | "ico-left"
  | "ico-right"
  | "ico-note"
  | "wing-pause"
  | "wing-frame"
  | "wing-swap"
  | "wing-keys"
  | "wing-up"
  | "wing-down"
  | "wing-left"
  | "wing-right";

const ICON_SRCS: Record<string, string> = {
  "dock-grid:ceramic": "icons/dock-grid-ceramic.png",
  "dock-grid:silky": "icons/dock-grid-silky.png",
  "dock-grid:obsidian": "icons/dock-grid-obsidian.png",
  "dock-store:ceramic": "icons/dock-store-ceramic.png",
  "dock-store:silky": "icons/dock-store-silky.png",
  "dock-store:obsidian": "icons/dock-store-obsidian.png",
  "dock-gear:ceramic": "icons/dock-gear-ceramic.png",
  "dock-gear:silky": "icons/dock-gear-silky.png",
  "dock-gear:obsidian": "icons/dock-gear-obsidian.png",
  "ico-back:ceramic": "icons/ico-back-ceramic.png",
  "ico-back:silky": "icons/ico-back-silky.png",
  "ico-back:obsidian": "icons/ico-back-obsidian.png",
  "ico-left:ceramic": "icons/ico-left-ceramic.png",
  "ico-left:silky": "icons/ico-left-silky.png",
  "ico-left:obsidian": "icons/ico-left-obsidian.png",
  "ico-right:ceramic": "icons/ico-right-ceramic.png",
  "ico-right:silky": "icons/ico-right-silky.png",
  "ico-right:obsidian": "icons/ico-right-obsidian.png",
  "ico-note:ceramic": "icons/ico-note-ceramic.png",
  "ico-note:silky": "icons/ico-note-silky.png",
  "ico-note:obsidian": "icons/ico-note-obsidian.png",
  "wing-pause:ceramic": "icons/wing-pause-ceramic.png",
  "wing-pause:silky": "icons/wing-pause-silky.png",
  "wing-pause:obsidian": "icons/wing-pause-obsidian.png",
  "wing-pause:pure": "icons/wing-pause-pure.png",
  "wing-frame:ceramic": "icons/wing-frame-ceramic.png",
  "wing-frame:silky": "icons/wing-frame-silky.png",
  "wing-frame:obsidian": "icons/wing-frame-obsidian.png",
  "wing-swap:ceramic": "icons/wing-swap-ceramic.png",
  "wing-swap:silky": "icons/wing-swap-silky.png",
  "wing-swap:obsidian": "icons/wing-swap-obsidian.png",
  "wing-swap:pure": "icons/wing-swap-pure.png",
  "wing-keys:pure": "icons/wing-keys-pure.png",
  "wing-up:ceramic": "icons/wing-up-ceramic.png",
  "wing-up:silky": "icons/wing-up-silky.png",
  "wing-up:obsidian": "icons/wing-up-obsidian.png",
  "wing-up:pure": "icons/wing-up-pure.png",
  "wing-down:ceramic": "icons/wing-down-ceramic.png",
  "wing-down:silky": "icons/wing-down-silky.png",
  "wing-down:obsidian": "icons/wing-down-obsidian.png",
  "wing-down:pure": "icons/wing-down-pure.png",
  "wing-left:ceramic": "icons/wing-left-ceramic.png",
  "wing-left:silky": "icons/wing-left-silky.png",
  "wing-left:obsidian": "icons/wing-left-obsidian.png",
  "wing-left:pure": "icons/wing-left-pure.png",
  "wing-right:ceramic": "icons/wing-right-ceramic.png",
  "wing-right:silky": "icons/wing-right-silky.png",
  "wing-right:obsidian": "icons/wing-right-obsidian.png",
  "wing-right:pure": "icons/wing-right-pure.png",
};

export function UiIcon(props: { kind: UiIconKind; theme: ThemeId | "pure"; box?: number }) {
  const src = () => {
    const k = `${props.kind}:${props.theme}`;
    return ICON_SRCS[k] ?? ICON_SRCS[`${props.kind}:obsidian`] ?? ICON_SRCS[`${props.kind}:pure`];
  };
  const box = () => props.box ?? 14;
  return (
    <View class="shrink-0 items-center justify-center" style={{ width: box(), height: box() }}>
      <Image class="w-[16] h-[16] shrink-0" src={src()} />
    </View>
  );
}
