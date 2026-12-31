// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

#include <mimalloc.h>

void oxidns_mimalloc_defaults(bool enabled) {
    if (!enabled) {
        // The linked constructor must not disable THP for the system allocator.
        mi_option_enable(mi_option_allow_thp);
        return;
    }

    // Explicit MIMALLOC_* settings take precedence over these defaults.
    mi_option_set_default(mi_option_allow_thp, 0);
    mi_option_set_default(mi_option_purge_delay, 100);
}
