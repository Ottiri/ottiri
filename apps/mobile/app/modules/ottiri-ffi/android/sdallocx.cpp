// aws-lc in the Rust core frees with sdallocx() when somebody defines it. React Native's
// libraries export a variable of that name (folly's pointer to the function of jemalloc), and
// the dynamic linker takes it: the core would jump into data and crash. This one belongs to our
// library alone, so aws-lc finds it first.
#include <cstddef>
#include <cstdlib>

extern "C" __attribute__((visibility("hidden"))) void sdallocx(void* memory, size_t, int) {
  free(memory);
}
