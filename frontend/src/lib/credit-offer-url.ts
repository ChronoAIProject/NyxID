import { z } from "zod";

export const offerId = z.uuid();

export function offerUrl(id: string) {
  return `${window.location.origin}/credits/offers/${id}`;
}

export function returnOfferId(returnTo?: string) {
  const id = offerId.safeParse(returnTo?.split("/").at(-1)).data;
  if (id && (returnTo === offerUrl(id) || returnTo === `/credits/offers/${id}`))
    return id;
}

export function offerLoginUrl(id: string) {
  return `/login?${new URLSearchParams({ enable_email: "true", return_to: offerUrl(id) })}`;
}
