if (typeof (globalThis as any).window === "undefined") {
  (globalThis as any).window = globalThis;
}
import "./timers.ts";
import { mount } from "@pocketjs/framework/solid";
import App from "./App.tsx";

mount(() => <App />);
