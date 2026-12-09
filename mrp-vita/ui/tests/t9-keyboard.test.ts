import { describe, expect, test } from "bun:test";
import {
  applyT9CandidateCommit,
  createHoldRepeater,
  formatT9InputPreview,
  isT9CursorBlinkOn,
  paginateT9Labels,
  stepT9Page,
  T9_DELETE_HOLD_DELAY_MS,
  T9_DELETE_REPEAT_INTERVAL_MS,
  T9_KEYPAD_KEYS,
  T9_PUNCTUATION,
  t9ModeLabel,
  t9ModesForField,
  t9NextMode,
} from "../src/t9-keyboard.ts";

describe("built-in UI T9 keyboard helpers", () => {
  test("cycles modes properly for Pinyin-enabled and password/ESB fields", () => {
    expect(t9ModesForField(true)).toEqual(["pinyin", "lower", "upper", "numeric"]);
    expect(t9ModesForField(false)).toEqual(["lower", "upper", "numeric"]);

    expect(t9NextMode("pinyin", true)).toBe("lower");
    expect(t9NextMode("lower", true)).toBe("upper");
    expect(t9NextMode("upper", true)).toBe("numeric");
    expect(t9NextMode("numeric", true)).toBe("pinyin");

    expect(t9NextMode("numeric", false)).toBe("lower");
    expect(t9ModeLabel("pinyin")).toBe("拼");
    expect(t9ModeLabel("numeric")).toBe("123");
  });

  test("commits continuous T9 phrases and preserves remaining digits for partial commits", () => {
    const full = applyT9CandidateCommit("", 32, "64426", {
      text: "你好",
      consumedDigits: 5,
      pinyin: "ni'hao",
    });
    expect(full).toEqual({ draft: "你好", remainderDigits: "" });

    const partial = applyT9CandidateCommit("", 32, "64426", {
      text: "你",
      consumedDigits: 2,
      pinyin: "ni",
    });
    expect(partial).toEqual({ draft: "你", remainderDigits: "426" });

    // Respects maxLen limit cleanly
    const capped = applyT9CandidateCommit("江湖～", 4, "542653", {
      text: "剑客",
      consumedDigits: 6,
      pinyin: "jian'ke",
    });
    expect(capped).toEqual({ draft: "江湖～剑", remainderDigits: "" });
  });

  test("paginates variable-width Chinese phrases and steps pages cleanly", () => {
    const words = ["不好意思", "仙剑问情", "组队", "刷怪", "你好", "我爱你", "谢谢", "加油", "再见", "晚安"];
    const p0 = paginateT9Labels(words, w => w, 0, 14);
    expect(p0.pageIndex).toBe(0);
    expect(p0.totalPages).toBeGreaterThan(1);
    expect(p0.items[0]).toBe("不好意思");

    const nextIdx = stepT9Page(words, w => w, 0, 1, 14);
    expect(nextIdx).toBeGreaterThan(0);
    const p1 = paginateT9Labels(words, w => w, nextIdx, 14);
    expect(p1.pageIndex).toBe(1);

    // Keypad has 12 classic T9 keys and punctuation includes `～`, `.`, `:`
    expect(T9_KEYPAD_KEYS.length).toBe(12);
    expect(T9_PUNCTUATION).toContain("～");
    expect(T9_PUNCTUATION).toContain(".");
    expect(T9_PUNCTUATION).toContain(":");
  });

  test("hold-to-repeat helper fires after initial delay, respects phase pause, and stops cleanly", () => {
    const rep = createHoldRepeater(T9_DELETE_HOLD_DELAY_MS, T9_DELETE_REPEAT_INTERVAL_MS);
    expect(rep.isActive()).toBe(false);
    expect(rep.step(1000)).toBe(false);

    rep.start(1000);
    expect(rep.isActive()).toBe(true);
    expect(rep.step(1000 + T9_DELETE_HOLD_DELAY_MS - 1)).toBe(false);
    expect(rep.step(1000 + T9_DELETE_HOLD_DELAY_MS)).toBe(true);
    expect(rep.step(1000 + T9_DELETE_HOLD_DELAY_MS + T9_DELETE_REPEAT_INTERVAL_MS - 1)).toBe(false);
    expect(rep.step(1000 + T9_DELETE_HOLD_DELAY_MS + T9_DELETE_REPEAT_INTERVAL_MS)).toBe(true);

    // Phase pause delays next repeat (e.g. after clearing T9 digits before deleting committed text)
    const now = 1000 + T9_DELETE_HOLD_DELAY_MS + T9_DELETE_REPEAT_INTERVAL_MS;
    rep.pauseUntil(now + 200);
    expect(rep.step(now + 100)).toBe(false);
    expect(rep.step(now + 200)).toBe(true);

    rep.stop();
    expect(rep.isActive()).toBe(false);
    expect(rep.step(now + 500)).toBe(false);
  });

  test("formats input preview keeping the active tail visible and computes cursor blink phase", () => {
    expect(formatT9InputPreview("江湖～剑客", 46)).toBe("江湖～剑客");
    expect(formatT9InputPreview("abcdefghij", 8)).toBe("..efghij");
    expect(formatT9InputPreview("江湖剑客仙剑问情侠客", 10)).toBe("..问情侠客");
    expect(formatT9InputPreview("", 20)).toBe("");

    expect(isT9CursorBlinkOn(1000, 1000)).toBe(true);
    expect(isT9CursorBlinkOn(1529, 1000)).toBe(true);
    expect(isT9CursorBlinkOn(1530, 1000)).toBe(false);
    expect(isT9CursorBlinkOn(2000, 1000)).toBe(true);
  });
});
