// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

/* Compares the sizes of the structures of the header with the arguments, in the order of the
 * header. */
#include <stdio.h>
#include <stdlib.h>

#include "../include/luxoutput.h"

static const size_t SIZES[] = {
    sizeof(lux_config), sizeof(lux_request), sizeof(lux_opened), sizeof(lux_ring_info), sizeof(lux_state),
    sizeof(lux_level), sizeof(lux_volume), sizeof(lux_support), sizeof(lux_event), sizeof(lux_android_callbacks),
};

int main(int count, char **arguments) {
    if ((size_t)count - 1 != sizeof SIZES / sizeof *SIZES) {
        fprintf(stderr, "%d structures in the library\n", count - 1);
        return 1;
    }
    for (int index = 1; index < count; ++index) {
        if (strtoul(arguments[index], NULL, 10) != SIZES[index - 1]) {
            fprintf(stderr, "structure %d: %s bytes in the library, %zu in the header\n",
                    index, arguments[index], SIZES[index - 1]);
            return 1;
        }
    }
    return 0;
}
