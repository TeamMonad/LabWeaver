// Computes [1,2] + [3,4] on the GPU and prints "4 6". Every CUDA call is checked; any
// error (including "no CUDA-capable device") prints the reason and exits 1.
#include <cstdio>
#include <cuda_runtime.h>

#define CHECK(call)                                                                   \
    do {                                                                              \
        cudaError_t error = (call);                                                   \
        if (error != cudaSuccess) {                                                   \
            std::fprintf(stderr, "cuda error: %s: %s\n", #call, cudaGetErrorString(error)); \
            return 1;                                                                 \
        }                                                                             \
    } while (0)

__global__ void add(const float *a, const float *b, float *c, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) {
        c[i] = a[i] + b[i];
    }
}

int main() {
    const int n = 2;
    const float a[n] = {1.0f, 2.0f};
    const float b[n] = {3.0f, 4.0f};
    float c[n] = {0.0f, 0.0f};
    float *da = nullptr, *db = nullptr, *dc = nullptr;
    CHECK(cudaMalloc(&da, sizeof a));
    CHECK(cudaMalloc(&db, sizeof b));
    CHECK(cudaMalloc(&dc, sizeof c));
    CHECK(cudaMemcpy(da, a, sizeof a, cudaMemcpyHostToDevice));
    CHECK(cudaMemcpy(db, b, sizeof b, cudaMemcpyHostToDevice));
    add<<<1, n>>>(da, db, dc, n);
    CHECK(cudaGetLastError());
    CHECK(cudaDeviceSynchronize());
    CHECK(cudaMemcpy(c, dc, sizeof c, cudaMemcpyDeviceToHost));
    CHECK(cudaFree(da));
    CHECK(cudaFree(db));
    CHECK(cudaFree(dc));
    if (c[0] != 4.0f || c[1] != 6.0f) {
        std::fprintf(stderr, "wrong result: %g %g\n", c[0], c[1]);
        return 1;
    }
    std::printf("%g %g\n", c[0], c[1]);
    return 0;
}
