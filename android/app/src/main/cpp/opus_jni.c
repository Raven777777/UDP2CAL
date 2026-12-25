#include <jni.h>
#include <opus.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <android/log.h>

#define TAG "OpusJNI"

/* 协议上限：单个 Opus 负载 1275 字节（对应 RTP 包 1287 字节） */
#define MAX_OPUS_PAYLOAD 1275

/* v3 固定 10 ms 帧：48 kHz 下为 480 采样/声道 */
#define FRAME_MS 10

typedef struct {
    OpusEncoder* encoder;
    int frame_size;
    int encode_count;
} EncoderState;

/*
 * FEC 开关归一化：UI/Prefs 用 2 表示"开"（历史哨兵值），但 Opus 1.6 中
 * fec_config=2 的语义是"启用 FEC 但音乐源不自动切 SILK"——默认 MUSIC/128kbps
 * 会一直走 CELT-only，永不产生 LBRR，FEC 实际无效。Windows 侧是 bool(1)，
 * 这里统一归一化为 1（非 0 即开），保证两端语义一致。
 */
static int normalize_fec_config(jint fec) {
    return (fec != 0) ? 1 : 0;
}

JNIEXPORT jlong JNICALL
Java_com_udp2cal_app_native_OpusNative_encoderCreate(
    JNIEnv* env, jclass clazz, jint sampleRate, jint bitrate,
    jint complexity, jint signalType, jint bandwidth,
    jint dtx, jint vbr, jint fec, jint packetLoss, jint vbrConstraint) {

    int err = 0;
    int frame_size = (sampleRate * FRAME_MS) / 1000;  // v3 固定 10 ms 帧（48 kHz → 480）
    // Prefs 传 3001..3004；OPUS_SET_SIGNAL 只接受 VOICE(3001)/MUSIC(3002)，
    // 3003/3004 必须映射成 MUSIC，否则 ctl 失败被静默忽略。
    int opusSignal = (signalType == OPUS_SIGNAL_VOICE) ? OPUS_SIGNAL_VOICE : OPUS_SIGNAL_MUSIC;
    int fecEnabled = normalize_fec_config(fec);
    int dredErr;

    OpusEncoder* enc = opus_encoder_create(sampleRate, 1, OPUS_APPLICATION_AUDIO, &err);
    if (err != OPUS_OK || enc == NULL) return 0;

#define CREATE_CTL_OR_FAIL(expr) do { \
    int ctl_err_ = opus_encoder_ctl(enc, expr); \
    if (ctl_err_ != OPUS_OK) { \
        __android_log_print(ANDROID_LOG_ERROR, TAG, \
            "Create: %s failed: %d", #expr, ctl_err_); \
        opus_encoder_destroy(enc); \
        return 0; \
    } \
} while (0)

    // 每个 ctl 都必须检查返回值：忽略失败会让 Kotlin 误以为参数已生效。
    // BITRATE 必须放在 BANDWIDTH 之后，因为 OPUS_SET_BANDWIDTH 会重置内部码率。
    CREATE_CTL_OR_FAIL(OPUS_SET_VBR(vbr));
    CREATE_CTL_OR_FAIL(OPUS_SET_DTX(dtx));
    CREATE_CTL_OR_FAIL(OPUS_SET_INBAND_FEC(fecEnabled));
    CREATE_CTL_OR_FAIL(OPUS_SET_PACKET_LOSS_PERC(packetLoss));
    // 防御：VBR=0 时 constraint 无意义，强制清零防止意外
    CREATE_CTL_OR_FAIL(OPUS_SET_VBR_CONSTRAINT(vbr ? vbrConstraint : 0));
    // DRED 不在本项目中启用：接收端没有 DRED 解析/恢复路径，
    // 发送端单方面打开只会白占码率。
    // OPUS_DRED=OFF 的构建里该 ctl 返回 OPUS_UNIMPLEMENTED（默认值本即 0），
    // 属预期；若未来启用 DRED 则要求返回 OK，确保仍被强制关闭。
    dredErr = opus_encoder_ctl(enc, OPUS_SET_DRED_DURATION(0));
    if (dredErr != OPUS_OK && dredErr != OPUS_UNIMPLEMENTED) {
        __android_log_print(ANDROID_LOG_ERROR, TAG,
            "Create: OPUS_SET_DRED_DURATION(0) failed: %d", dredErr);
        opus_encoder_destroy(enc);
        return 0;
    }
    CREATE_CTL_OR_FAIL(OPUS_SET_COMPLEXITY(complexity));
    CREATE_CTL_OR_FAIL(OPUS_SET_SIGNAL(opusSignal));
    CREATE_CTL_OR_FAIL(OPUS_SET_BANDWIDTH(bandwidth));
    CREATE_CTL_OR_FAIL(OPUS_SET_BITRATE(bitrate * 1000));

#undef CREATE_CTL_OR_FAIL

    EncoderState* state = (EncoderState*)malloc(sizeof(EncoderState));
    if (state == NULL) { opus_encoder_destroy(enc); return 0; }
    state->encoder     = enc;
    state->frame_size  = frame_size;
    state->encode_count = 0;

    __android_log_print(ANDROID_LOG_INFO, TAG,
        "Encoder: sr=%d br=%dk cplx=%d sig=%d bw=%d dtx=%d vbr=%d fec=%d pl=%d vbrc=%d",
        sampleRate, bitrate, complexity, signalType, bandwidth, dtx, vbr, fecEnabled,
        packetLoss, vbrConstraint);

    return (jlong)(uintptr_t)state;
}

JNIEXPORT jint JNICALL
Java_com_udp2cal_app_native_OpusNative_encoderEncodeTo(
    JNIEnv* env, jclass clazz, jlong handle, jshortArray pcmData,
    jbyteArray dest, jint offset) {

    if (handle == 0) return -1;
    if (pcmData == NULL || dest == NULL) return -1;
    EncoderState* state = (EncoderState*)(uintptr_t)handle;

    jsize len = (*env)->GetArrayLength(env, pcmData);
    if (len < state->frame_size) return -1;

    // ⚠ 双重边界守卫
    // 1) 静态阈值守卫：编码前确保剩余空间 ≥ 1275（协议规定的单帧负载上限）
    // 2) 动态精确守卫：编码后检查实际 nbBytes 是否越界
    jsize destLen = (*env)->GetArrayLength(env, dest);
    if (offset < 0 || offset >= destLen || (destLen - offset) < MAX_OPUS_PAYLOAD) {
        __android_log_print(ANDROID_LOG_ERROR, TAG,
            "Static overflow guard: destLen=%d offset=%d", destLen, offset);
        return -1;
    }

    jshort* pcm = (*env)->GetShortArrayElements(env, pcmData, NULL);
    if (pcm == NULL) return -1;

    // 输出缓冲严格取 1275 字节：opus_encode 会把码率钳制在该上限内，
    // 物理上不可能产出超过 RTP/Opus 允许的负载（超限宁可整帧丢弃也不截断）
    unsigned char packet[MAX_OPUS_PAYLOAD];
    int nbBytes = opus_encode(state->encoder, (const opus_int16*)pcm,
                               state->frame_size, packet, sizeof(packet));
    (*env)->ReleaseShortArrayElements(env, pcmData, pcm, JNI_ABORT);

    if (nbBytes < 0) return -1;

    // 动态精确守卫：编码后再次校验实际大小
    if (destLen - offset < (jsize)nbBytes) {
        __android_log_print(ANDROID_LOG_ERROR, TAG,
            "Dynamic overflow guard: destLen=%d offset=%d nbBytes=%d", destLen, offset, nbBytes);
        return -1;
    }

    state->encode_count++;
    if (state->encode_count % 100 == 0) {
        __android_log_print(ANDROID_LOG_DEBUG, TAG,
            "Audit: frame=%d in=%d out=%d ratio=%d%%",
            state->encode_count, state->frame_size * 2, nbBytes,
            (nbBytes * 100) / (state->frame_size * 2));
    }

    // 写入预分配的 dest 缓冲区，零分配；Get* 失败时前面已释放 pcm。
    jbyte* destBytes = (*env)->GetByteArrayElements(env, dest, NULL);
    if (destBytes == NULL) return -1;
    memcpy(destBytes + offset, packet, nbBytes);
    (*env)->ReleaseByteArrayElements(env, dest, destBytes, 0);

    return nbBytes;
}

JNIEXPORT jint JNICALL
Java_com_udp2cal_app_native_OpusNative_encoderGetFrameSize(
    JNIEnv* env, jclass clazz, jlong handle) {
    if (handle == 0) return 0;
    return ((EncoderState*)(uintptr_t)handle)->frame_size;
}

JNIEXPORT jboolean JNICALL
Java_com_udp2cal_app_native_OpusNative_encoderUpdate(
    JNIEnv* env, jclass clazz, jlong handle,
    jint complexity, jint signalType, jint bandwidth,
    jint dtx, jint vbr, jint bitrate,
    jint fec, jint packetLoss, jint vbrConstraint) {
    if (handle == 0) return JNI_FALSE;
    EncoderState* state = (EncoderState*)(uintptr_t)handle;
    // Prefs 传 3001..3004；映射到 Opus 只接受的 VOICE/MUSIC。
    int opusSignal = (signalType == OPUS_SIGNAL_VOICE) ? OPUS_SIGNAL_VOICE : OPUS_SIGNAL_MUSIC;
    int fecEnabled = normalize_fec_config(fec);
    int dredErr;

#define UPDATE_CTL_OR_FAIL(expr) do { \
    int ctl_err_ = opus_encoder_ctl(state->encoder, expr); \
    if (ctl_err_ != OPUS_OK) { \
        __android_log_print(ANDROID_LOG_WARN, TAG, \
            "Update: %s failed: %d", #expr, ctl_err_); \
        return JNI_FALSE; \
    } \
} while (0)

    // 任一 ctl 失败都上报 false，Kotlin 侧据此不标记已生效。
    // BITRATE 必须放在 BANDWIDTH 之后，因为 OPUS_SET_BANDWIDTH 会重置内部码率。
    UPDATE_CTL_OR_FAIL(OPUS_SET_COMPLEXITY(complexity));
    UPDATE_CTL_OR_FAIL(OPUS_SET_SIGNAL(opusSignal));
    UPDATE_CTL_OR_FAIL(OPUS_SET_BANDWIDTH(bandwidth));
    UPDATE_CTL_OR_FAIL(OPUS_SET_DTX(dtx));
    UPDATE_CTL_OR_FAIL(OPUS_SET_VBR(vbr));
    UPDATE_CTL_OR_FAIL(OPUS_SET_INBAND_FEC(fecEnabled));
    UPDATE_CTL_OR_FAIL(OPUS_SET_PACKET_LOSS_PERC(packetLoss));
    // DRED 始终关闭（接收端不支持解析/恢复）；未编入构建时返回
    // OPUS_UNIMPLEMENTED 属预期（默认值本即 0）。
    dredErr = opus_encoder_ctl(state->encoder, OPUS_SET_DRED_DURATION(0));
    if (dredErr != OPUS_OK && dredErr != OPUS_UNIMPLEMENTED) {
        __android_log_print(ANDROID_LOG_WARN, TAG,
            "Update: OPUS_SET_DRED_DURATION(0) failed: %d", dredErr);
        return JNI_FALSE;
    }
    // 防御：VBR=0 时 constraint 无意义，强制清零防止意外
    UPDATE_CTL_OR_FAIL(OPUS_SET_VBR_CONSTRAINT(vbr ? vbrConstraint : 0));
    UPDATE_CTL_OR_FAIL(OPUS_SET_BITRATE(bitrate * 1000));

#undef UPDATE_CTL_OR_FAIL

    __android_log_print(ANDROID_LOG_DEBUG, TAG,
        "Update: cplx=%d sig=%d bw=%d dtx=%d vbr=%d br=%dk fec=%d pl=%d vbrc=%d",
        complexity, signalType, bandwidth, dtx, vbr, bitrate, fecEnabled,
        packetLoss, vbrConstraint);
    return JNI_TRUE;
}

JNIEXPORT void JNICALL
Java_com_udp2cal_app_native_OpusNative_encoderDestroy(
    JNIEnv* env, jclass clazz, jlong handle) {
    if (handle == 0) return;
    EncoderState* state = (EncoderState*)(uintptr_t)handle;
    if (state->encoder) { opus_encoder_destroy(state->encoder); state->encoder = NULL; }
    free(state);
}
