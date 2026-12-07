import { Image, View } from "@pocketjs/framework/components";

export type IconName =
  | "direction"
  | "cross"
  | "circle"
  | "square"
  | "triangle"
  | "select"
  | "start"
  | "shoulder"
  | "play";

export function MenuIcon(props: { name: IconName; isLight?: boolean; theme?: string }) {
  switch (props.name) {
    case "direction":
      return (
        <View class="w-[14] h-[14] shrink-0 items-center justify-center">
          <Image class="w-[16] h-[16] shrink-0" src="icons/dpad.png" />
        </View>
      );
    case "cross":
      return (
        <View class="w-[14] h-[14] shrink-0 items-center justify-center">
          <Image class="w-[16] h-[16] shrink-0" src="icons/cross.png" />
        </View>
      );
    case "circle":
      return (
        <View class="w-[14] h-[14] shrink-0 items-center justify-center">
          <Image class="w-[16] h-[16] shrink-0" src="icons/circle.png" />
        </View>
      );
    case "square":
      return (
        <View class="w-[14] h-[14] shrink-0 items-center justify-center">
          <Image class="w-[16] h-[16] shrink-0" src="icons/square.png" />
        </View>
      );
    case "triangle":
      return (
        <View class="w-[14] h-[14] shrink-0 items-center justify-center">
          <Image class="w-[16] h-[16] shrink-0" src="icons/triangle.png" />
        </View>
      );
    case "shoulder":
      return (
        <View class="flex-row shrink-0 items-center gap-[1]">
          <View class="w-[16] h-[12] shrink-0 items-center justify-center">
            <Image class="w-[16] h-[16] shrink-0" src="icons/l.png" />
          </View>
          <View class="w-[16] h-[12] shrink-0 items-center justify-center">
            <Image class="w-[16] h-[16] shrink-0" src="icons/r.png" />
          </View>
        </View>
      );
    case "select":
      return (
        <View class="w-[24] h-[12] shrink-0 items-center justify-center">
          <Image class="w-[32] h-[16] shrink-0" src="icons/select.png" />
        </View>
      );
    case "start":
      return (
        <View class="w-[24] h-[12] shrink-0 items-center justify-center">
          <Image class="w-[32] h-[16] shrink-0" src="icons/start.png" />
        </View>
      );
    case "play":
      return (
        <View class="w-[12] h-[12] shrink-0 items-center justify-center">
          <Image class="w-[16] h-[16] shrink-0" src="icons/play.png" />
        </View>
      );
  }
}
