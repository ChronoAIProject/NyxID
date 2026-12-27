import { describe, expect, it } from "vitest";
import { describeSchedule, expression, intervals, localStart, timing } from "./workspace-recurrence";

describe("workspace recurring work", () => {
  it("round trips presets and preserves custom schedules", () => {
    for (const cron of [...intervals.map(n => "*/" + n + " * * * *"), "0 * * * *", "5 10 * * *",
      "15 9 * * 1-5", "30 18 * * 0", "10 22 1 * *", "0 9 * * MON,WED"]) {
      expect(expression(timing(cron))).toBe(cron);
      expect(describeSchedule(cron)).not.toBe("");
    }
    expect(intervals.every(n => Number(n) >= 5 && 60 % Number(n) === 0)).toBe(true);
  });
  it("respects the receiver's gap and fold instants and renders the viewer's local zone", () => {
    const ny = "America/New_York";
    expect(localStart("2027-03-14T06:59:00Z", ny)).toMatch(/1:59.*EST/);
    expect(localStart("2027-03-14T07:00:00Z", ny)).toMatch(/3:00.*EDT/);
    expect(localStart("2027-11-07T05:30:00Z", ny)).toMatch(/1:30.*EDT/);
    expect(localStart("2027-11-07T06:30:00Z", ny)).toMatch(/1:30.*EST/);
    expect(localStart("2027-03-14T07:00:00Z", "Europe/London")).toMatch(/7:00/);
  });
});
