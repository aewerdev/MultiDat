int depth(int n) { int pad[50]; pad[0] = n; return depth(n + 1) + pad[0]; }
int main() {
    printf("before\n");
    depth(0);
    return 0;
}
