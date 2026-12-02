// Preserve the established C++ preference loss and Adam; keep the label loop native.
#include <cmath>
#include <cstdint>
#include <cstring>
#include <stdexcept>
#include <string>

struct AceRow {
    uint8_t raw[68];
    float features[31];
    int32_t action, role, trainable;
};
static_assert(sizeof(AceRow) == 204);
using Ace = int (*)(void*, const uint8_t*, const float*, int, float, float*, int);
static thread_local std::string error;

extern "C" const char* ace_batch_error() { return error.c_str(); }
extern "C" int ace_batch(void* function, void** models, const AceRow* rows,
                         int count, uint64_t* accepted, float* loss) {
    try {
        if (!function || !models || !rows || count < 1 || count > 512)
            throw std::invalid_argument("Invalid Ace batch");
        auto api = reinterpret_cast<Ace>(function);
        *accepted = 0;
        *loss = 0;
        for (int i = 0; i < count; ++i) {
            const auto& row = rows[i];
            if (row.role < 0 || row.role > 3 || !models[row.role >= 2])
                throw std::invalid_argument("Invalid role/model");
            if (!row.trainable) continue;
            float out[3]{};
            if (api(models[row.role >= 2], row.raw, row.features, row.action, 1e-4f, out, 1))
                throw std::runtime_error("Established Ace preference update failed");
            for (float value : out)
                if (!std::isfinite(value)) throw std::runtime_error("Nonfinite Ace update");
            *accepted += out[2] > 0;
            *loss += out[0];
        }
        error.clear();
        return 0;
    } catch (const std::exception& e) {
        error = e.what();
        return -1;
    }
}
