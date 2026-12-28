import { expect, it } from "vitest";
import { departmentTree, type Branch } from "./department-tree";

type Row = { id: string; name: string; lead?: string; agents: string[] };
const people = new Set(["nora", "arthur", "felix", "iris", "hugo"]);
const shape = (branch: Branch<Row>): unknown => [
  branch.label, branch.rows.map(row => row.id + (row.also ? " also " + row.also : "")), branch.children.map(shape),
];

it("shows someone once, in the department furthest down", () => {
  const departments = [
    { id: "a", name: "Studio", lead: "nora", agents: ["arthur", "felix", "iris", "hugo"] },
    { id: "b", name: "Studio Engineering", lead: "felix", agents: ["iris"] },
    { id: "c", name: "Studio Review", lead: "hugo", agents: [] },
  ];
  const { roots, memberships } = departmentTree(departments, people);
  expect(roots.map(shape)).toEqual([["Studio", ["nora", "arthur"], [
    ["Engineering", ["felix", "iris"], []], ["Review", ["hugo"], []],
  ]]]);
  expect(memberships.get("iris")).toHaveLength(2);
});

it("still names a second department that is not above the first", () => {
  const departments = [
    { id: "a", name: "Studio", lead: "nora", agents: ["felix"] },
    { id: "b", name: "Studio Engineering", lead: "felix", agents: ["iris"] },
    { id: "c", name: "Support", lead: "hugo", agents: ["iris"] },
  ];
  const { roots } = departmentTree(departments, people);
  expect(roots.map(shape)).toEqual([
    ["Studio", ["nora"], [["Engineering", ["felix", "iris also Support"], []]]],
    ["Support", ["hugo", "iris also Studio Engineering"], []],
  ]);
});
