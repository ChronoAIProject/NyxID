import "@/i18n";
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { BillingMultiSelect } from "./billing-multi-select";

function fixture() {
  const onChange = vi.fn();
  const onOpenChange = vi.fn();
  const renderPicker = (open: boolean, values = ["images", "output"]) => (
    <>
      <BillingMultiSelect
        label="Metrics"
        itemLabel="Metric"
        options={[{ id: "images", label: "Images" }, { id: "output", label: "Output tokens" }]}
        values={values}
        onChange={onChange}
        open={open}
        onOpenChange={onOpenChange}
      />
      <button type="button">Outside</button>
    </>
  );
  const view = render(renderPicker(false));
  return {
    setOpen: (open: boolean, values?: string[]) => view.rerender(renderPicker(open, values)),
    images: screen.getByRole("button", { name: "Edit metric filter: Images" }),
    output: screen.getByRole("button", { name: "Edit metric filter: Output tokens" }),
    trigger: screen.getByRole("button", { name: "Filter metrics" }),
    onChange,
    onOpenChange,
  };
}

const search = () => screen.getByRole("textbox", { name: "Search metrics" });
const closePicker = () => fireEvent.keyDown(search(), { key: "Escape" });
const flushClose = () => act(() => { vi.runOnlyPendingTimers(); });

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it.each(["externally", "through another Edit button"])("ignores an old close when the picker reopens %s", (reopen) => {
  vi.useFakeTimers();
  const picker = fixture();
  picker.onOpenChange.mockImplementation((open: boolean) => picker.setOpen(open));
  fireEvent.click(picker.images);
  closePicker();
  if (reopen === "externally") picker.setOpen(true);
  else fireEvent.click(picker.output);
  const reopenedSearch = search();
  expect(reopenedSearch).toHaveFocus();
  flushClose();
  expect(reopenedSearch).toHaveFocus();
  fireEvent.click(screen.getByRole("button", { name: "Done" }));
  flushClose();
  expect(reopen === "externally" ? picker.trigger : picker.output).toHaveFocus();
  expect(picker.onChange).not.toHaveBeenCalled();
});

it("ignores an Edit request refused by the controller", () => {
  vi.useFakeTimers();
  const picker = fixture();
  fireEvent.click(picker.images);
  expect(picker.onOpenChange).toHaveBeenCalledWith(true);
  expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
  picker.setOpen(true);
  closePicker();
  picker.setOpen(false);
  flushClose();
  expect(picker.trigger).toHaveFocus();
});

it.each(["removed", "unable to take focus"])("falls back when the opening Edit button is %s", (opener) => {
  vi.useFakeTimers();
  const picker = fixture();
  picker.onOpenChange.mockImplementation((open: boolean) => picker.setOpen(open));
  fireEvent.click(picker.images);
  if (opener === "removed") {
    picker.setOpen(true, ["output"]);
    picker.onOpenChange.mockImplementation((open: boolean) => picker.setOpen(open, ["output"]));
  } else {
    vi.spyOn(picker.images, "focus").mockImplementation(() => {});
  }
  closePicker();
  flushClose();
  expect(picker.trigger).toHaveFocus();
});

it("preserves the outside target when an Edit opening is dismissed outside", async () => {
  const user = userEvent.setup();
  const picker = fixture();
  picker.onOpenChange.mockImplementation((open: boolean) => picker.setOpen(open));
  await user.click(picker.images);
  const outside = screen.getByRole("button", { name: "Outside" });
  await user.click(outside);
  expect(outside).toHaveFocus();
  expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
});
