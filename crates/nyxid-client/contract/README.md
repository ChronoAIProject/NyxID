# What NyxID and this library agree on

`claims.json` has one example of each token and answer that the library reads. Two tests hold them
together:

- NyxID's own tests sign and answer with the real code and compare the result with these examples. See
  `backend/src/client_contract.rs`.
- The library's tests read these examples. See `tests/contract.rs`.

So a change in NyxID that would break the products that use this library fails in NyxID's own checks.
Fields that NyxID adds do no harm. If a field here must change or go, release a library that can read
both first, and move the products to it.
