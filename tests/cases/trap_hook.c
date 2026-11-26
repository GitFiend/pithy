// The C side of trap_hook.pithy. The hooks run the newest first, once, and
// before the trap's message.
#include <stdio.h>

int pithy_on_trap(void (*hook)(void));

static void first(void) {
  printf("first hook\n");
  fflush(stdout);
}

static void second(void) {
  printf("second hook\n");
  fflush(stdout);
}

void register_hooks(void) {
  pithy_on_trap(first);
  pithy_on_trap(second);
}
