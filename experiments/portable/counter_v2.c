#include <stdint.h>

int32_t abi_version(void) { return 1; }
int32_t schema(void) { return 2; }

uint64_t migrate(int32_t from, uint64_t state) {
    if (from == 1) return (uint32_t)state;
    if (from == 2) return state;
    __builtin_trap();
}

uint64_t step(uint64_t state, int32_t delta) {
    if (delta < 0) __builtin_trap();
    uint32_t count = (uint32_t)state + (uint32_t)delta;
    uint32_t handled = (uint32_t)(state >> 32) + 1u;
    return ((uint64_t)handled << 32) | count;
}
