// 教学反例（超时）：读到数后不退出，评测会因超时记 0。
#include <bits/stdc++.h>
using namespace std;

int main() { long long a, b; cin >> a >> b; cout << a + b << "\n"; for (;;) { } }
