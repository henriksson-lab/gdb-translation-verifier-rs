#include <stdio.h>

int add(int a, int b) {
    int r = a + b;
    return r;
}

int mul(int a, int b) {
    int r = a * b;
    return r;
}

int main(int argc, char **argv) {
    int x = add(2, 3);
    int y = mul(x, 4);
    printf("%d\n", y);
    return 0;
}
