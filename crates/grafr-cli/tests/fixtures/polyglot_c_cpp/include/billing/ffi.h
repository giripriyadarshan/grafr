#ifndef BILLING_FFI_H
#define BILLING_FFI_H

#ifdef __cplusplus
extern "C" {
#endif

typedef struct BillingResult {
    int ok;
    int fee_cents;
} BillingResult;

/// Exported C FFI entrypoint for cross-language billing calls.
int billing_ffi_charge(int amount_cents);

#ifdef __cplusplus
}
#endif

#endif // BILLING_FFI_H
