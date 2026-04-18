#include <stdio.h>

int helper(int n) {
    return n * 2;
}

int compute(int n) {
    int a = helper(n);
    int b = helper(n - 1);
    return a + b;
}

int main(void) {
    int r = compute(5);
    printf("%d\n", r);
    return 0;
}
