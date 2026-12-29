#include "billing/ffi.h"
#include <stdio.h>

static int validate_amount(int amount_cents) {
    return amount_cents > 0;
}

int billing_ffi_charge(int amount_cents) {
    if (!validate_amount(amount_cents)) {
        return -1;
    }
    return amount_cents / 30;
}
