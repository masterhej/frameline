#pragma once

/*
 * Fallback for x86 builds when the system SIMDe package is unavailable.
 * OBS uses the native alias interface; on SSE2-capable x86 targets SIMDe's
 * aliases are the compiler intrinsics supplied by emmintrin.h.  This file is
 * only considered after normal system include paths (see the Makefile), so a
 * full SIMDe installation always takes precedence.
 */
#if defined(__SSE2__)
#include <emmintrin.h>
#else
#error "install the system SIMDe headers for non-SSE2 targets"
#endif
