// 教学反例（部分正确）：用 int 读数，大数相加会溢出失败。
#include <bits/stdc++.h>
using namespace std;

int main() { int a, b; if (!(cin >> a >> b)) return 0; cout << a + b << "\n"; }
