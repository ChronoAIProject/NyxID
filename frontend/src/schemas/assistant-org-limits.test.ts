import {expect,it} from "vitest";
import {nyxBotOrgLimitsSchema,nyxBotOrgLimitFormSchema} from "./assistant-nyxagent";
it("validates organization limits and counts without admitting execution preferences", () => {
  const entry = {org_id:"org",name:"Metacortex",slug:"metacortex",role:"admin",can_edit:true,live_specialists:8,max_live_subagents:8};
  expect(nyxBotOrgLimitsSchema.parse({organizations:[entry],max_live_subagents_limit:32}).organizations[0]).toEqual(entry);
  for (const value of [-1,33,1.5,Number.NaN]) expect(nyxBotOrgLimitFormSchema(32).safeParse({max_live_subagents:value}).success).toBe(false);
  for (const value of [0,8,32]) expect(nyxBotOrgLimitFormSchema(32).safeParse({max_live_subagents:value}).success).toBe(true);
  expect(nyxBotOrgLimitsSchema.safeParse({organizations:[{...entry,role:"viewer"}],max_live_subagents_limit:32}).success).toBe(false);
});

it("accepts a future server ceiling while enforcing it only in the form", () => {
  const org = {org_id:"org",name:"Team",slug:"team",role:"admin",can_edit:true,live_specialists:100,max_live_subagents:40};
  expect(nyxBotOrgLimitsSchema.parse({organizations:[org],max_live_subagents_limit:64}).organizations[0]?.max_live_subagents).toBe(40);
  for (const max_live_subagents_limit of [0,1,64]) {
    expect(nyxBotOrgLimitsSchema.safeParse({organizations:[],max_live_subagents_limit}).success).toBe(true);
  }
  expect(nyxBotOrgLimitFormSchema(64).safeParse({max_live_subagents:64}).success).toBe(true);
  expect(nyxBotOrgLimitFormSchema(64).safeParse({max_live_subagents:65}).success).toBe(false);
  expect(nyxBotOrgLimitsSchema.safeParse({organizations:[{...org,max_live_subagents:-1}],max_live_subagents_limit:64}).success).toBe(false);
});
