import { createMemo, For, Show, type JSX } from "solid-js";
import { Text, View } from "@pocketjs/framework/components";
import { UiIcon } from "./Icons.tsx";
import { MenuIcon, type IconName } from "./MenuIcon.tsx";
import {
  calcScrollOffset,
  calcScrollThumb,
  LIST_TRACK_HEIGHT,
  LIST_VISIBLE_ROWS,
} from "./list-scroll.ts";
import type { ThemeColors } from "./theme.ts";

export interface FooterItem {
  icon: IconName;
  label: string;
  onPress?: () => void;
}

export function V34Canvas(props: { theme: ThemeColors; children: JSX.Element }) {
  return (
    <View
      class="absolute inset-0"
      style={{
        width: 480,
        height: 272,
        bgColor: props.theme.shellBg,
      }}
    >
      {props.children}
    </View>
  );
}

export function IndexClearPill(props: {
  theme: ThemeColors;
  onPress: () => void;
}) {
  return (
    <View
      focusable
      onPress={props.onPress}
      class="flex-row items-center justify-center"
      style={{
        height: 18,
        paddingL: 9,
        paddingR: 9,
        radius: 999,
        bgColor: props.theme.accentTileBg,
        borderWidth: 1,
        borderColor: props.theme.accent,
      }}
    >
      <Text
        class="text-2xs text-center"
        style={{
          textColor: props.theme.accent,
        }}
      >
        清除索引
      </Text>
    </View>
  );
}

export function ListScrollbar(props: {
  theme: ThemeColors;
  total: number;
  top: number;
  pageSize?: number;
  trackHeight?: number;
  insetR?: number;
  insetT?: number;
  active?: boolean;
}) {
  const pageSize = () => props.pageSize ?? LIST_VISIBLE_ROWS;
  const trackH = () => props.trackHeight ?? LIST_TRACK_HEIGHT;
  const thumbH = createMemo(() => calcScrollThumb(trackH(), props.total, pageSize()));
  const thumbTop = createMemo(() => calcScrollOffset(trackH(), thumbH(), props.top, props.total, pageSize()));
  const scrollable = createMemo(() => props.total > pageSize());
  return (
    <View
      class="absolute"
      style={{
        insetR: props.insetR ?? 5,
        insetT: props.insetT ?? 6,
        width: 4,
        height: trackH(),
        radius: 999,
        bgColor: props.theme.scrollTrack,
      }}
    >
      <View
        class="absolute"
        style={{
          insetL: 0,
          insetT: thumbTop(),
          width: 4,
          height: thumbH(),
          radius: 999,
          bgColor: props.active
            ? props.theme.accent
            : scrollable()
              ? props.theme.scrollThumb
              : props.theme.hairline,
        }}
      />
    </View>
  );
}

export function V34SubHeader(props: {
  theme: ThemeColors;
  backLabel?: string;
  onBack?: () => void;
  title?: string;
  center?: JSX.Element;
  right?: JSX.Element;
  sideWidth?: number;
}) {
  const leftW = () => props.sideWidth ?? 112;
  const rightW = () => props.sideWidth ?? 136;
  return (
    <View
      class="absolute flex-row items-center justify-between"
      style={{ insetL: 16, insetT: 0, width: 448, height: 34 }}
    >
      <View class="flex-row items-center" style={{ width: leftW() }}>
        <Show when={props.onBack}>
          <View
            focusable
            onPress={props.onBack}
            class="flex-row items-center gap-[3]"
            style={{ height: 22 }}
          >
            <UiIcon kind="ico-back" theme={props.theme.id} box={12} />
            <Text class="text-xs" style={{ textColor: props.theme.ink2 }}>
              {props.backLabel ?? "游戏库"}
            </Text>
          </View>
        </Show>
      </View>

      <View class="flex-1 items-center justify-center">
        <Show when={props.center} fallback={
          <Show when={props.title}>
            <Text class="text-xs" style={{ textColor: props.theme.ink }}>
              {props.title}
            </Text>
          </Show>
        }>
          {props.center}
        </Show>
      </View>

      <View class="flex-row items-center justify-end" style={{ width: rightW() }}>
        {props.right}
      </View>
    </View>
  );
}

export function V34Footer(props: {
  theme: ThemeColors;
  left: readonly FooterItem[];
  right?: readonly FooterItem[];
}) {
  const renderGroup = (items: readonly FooterItem[]) => (
    <View class="flex-row items-center gap-[10]">
      <For each={items}>
        {item => (
          <View
            focusable={!!item.onPress}
            onPress={item.onPress}
            class="flex-row items-center gap-[4]"
            style={{ height: 22 }}
          >
            <MenuIcon name={item.icon} />
            <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>
              {item.label}
            </Text>
          </View>
        )}
      </For>
    </View>
  );

  return (
    <View
      class="absolute flex-col"
      style={{ insetL: 16, insetT: 247, width: 448, height: 25 }}
    >
      <View style={{ width: 448, height: 1, bgColor: props.theme.hairline }} />
      <View class="flex-row items-center justify-between" style={{ width: 448, height: 24 }}>
        {renderGroup(props.left)}
        <Show when={props.right && props.right.length > 0}>
          {renderGroup(props.right!)}
        </Show>
      </View>
    </View>
  );
}

export function V34Switch(props: {
  theme: ThemeColors;
  value: boolean;
  onToggle: () => void;
}) {
  return (
    <View
      focusable
      onPress={props.onToggle}
      class={props.value ? "flex-row items-center justify-end" : "flex-row items-center justify-start"}
      style={{
        width: 28,
        height: 15,
        radius: 999,
        paddingL: 2,
        paddingR: 2,
        bgColor: props.value ? props.theme.accent : props.theme.wellBg,
        borderWidth: props.value ? 0 : 1,
        borderColor: props.value ? "#00000000" : props.theme.cardBorder,
      }}
    >
      <View
        style={{
          width: 11,
          height: 11,
          radius: 999,
          bgColor: "#ffffff",
        }}
      />
    </View>
  );
}
