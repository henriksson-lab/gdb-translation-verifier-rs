#include <stdio.h>

int leaf(int n) { return n + 1; }
int branch_a(int n) { return leaf(n); }
int branch_b(int n) { return leaf(n); }
int entry(int n) { return branch_a(n); }
int main(void) { printf("%d\n", entry(3)); return 0; }
