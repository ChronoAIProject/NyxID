import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect } from "vitest";

// Coverage runs on shared CI runners can take more than the default 1 s to
// open or close the review dialog after a save.
const REVIEW_WAIT = { timeout: 5_000 };

/** An explicit second click proves edits are reviewed before the existing write. */
export async function confirmChanges(waitForClose = true) {
  const review = await screen.findByLabelText(
    "Review changes",
    { selector: '[role="dialog"]' },
    REVIEW_WAIT,
  );
  fireEvent.click(within(review).getByRole("button", { name: "Save changes" }));
  if (waitForClose) await waitFor(() => expect(review).not.toBeInTheDocument(), REVIEW_WAIT);
}
