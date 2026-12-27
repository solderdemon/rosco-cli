#include <stdio.h>

int main(void) {
  printf("Hello from rosco_m68k! pi is about %.4f\n", 3.14159265);

  // Returning from main() runs exit(), which hands the board back to the
  // firmware.
  return 0;
}
