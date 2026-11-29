#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreMedia/CoreMedia.h>
#import <Foundation/Foundation.h>
#include <dispatch/dispatch.h>
#include <math.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum {
    REMOTERS_AUDIO_SAMPLE_RATE = 48000,
    REMOTERS_AUDIO_CHANNELS = 2,
    REMOTERS_AUDIO_BUFFER_FRAMES = 960,
    REMOTERS_AUDIO_BUFFER_SAMPLES = REMOTERS_AUDIO_BUFFER_FRAMES * REMOTERS_AUDIO_CHANNELS,
    REMOTERS_AUDIO_NUM_BUFFERS = 5,
    REMOTERS_AUDIO_RING_CAPACITY = 24000, // 250 ms at 48 kHz stereo
    REMOTERS_AUDIO_TARGET_SAMPLES = 3840, // 40 ms at 48 kHz stereo
    REMOTERS_AUDIO_MAX_SAMPLES = 9600,    // 100 ms max drift at 48 kHz stereo
    REMOTERS_MIC_CHANNELS = 1,
    REMOTERS_MIC_BUFFER_FRAMES = 960,
    REMOTERS_MIC_NUM_BUFFERS = 4,
    REMOTERS_MIC_OK = 0,
    REMOTERS_MIC_ERR_FAILED = -1,
    REMOTERS_MIC_ERR_PERMISSION_DENIED = -2,
    REMOTERS_MIC_ERR_NO_DEVICE = -3,
};

// Minimum uptime before an unexpected IsRunning->0 drop is treated as a fresh failure rather
// than a flapping output device (prevents tight recreate loops on a broken/sleeping device).
static const uint64_t REMOTERS_AUDIO_STABLE_UPTIME_NS = 5ULL * NSEC_PER_SEC;

// Lock-ordering invariant for RemotersMacosAudioPlayer:
// - `lock` is a strict LEAF lock protecting ONLY `closing`, `stopping_queue`, and the ring
//   buffer (`ring`, `head`, `count`).
// - NEVER call any CoreAudio API (`AudioQueue*`, `AudioObject*`) or `dispatch_sync` while
//   holding `lock`.
// - In default-output mode (`follow_default_device == true`), all AudioQueue creation/disposal,
//   `destroyed`, `retry_attempt`, `retry_timer`, `queue_started_ns`, and `last_start_error`
//   mutations happen exclusively on the serial `control_queue`.
typedef struct {
    AudioQueueRef queue;
    AudioQueueBufferRef buffers[REMOTERS_AUDIO_NUM_BUFFERS];
    pthread_mutex_t lock;
    bool closing;
    bool stopping_queue;
    bool follow_default_device;
    bool destroyed;              // control_queue-only
    bool has_device_listener;
    uint32_t retry_attempt;      // control_queue-only
    uint64_t queue_started_ns;   // control_queue-only
    OSStatus last_start_error;   // control_queue-only (for rate-limited diagnostics)
    void *control_queue;         // retained dispatch_queue_t (immutable after create until destroy)
    void *retry_timer;           // retained dispatch_source_t (control_queue-only)
    void *device_listener_block; // retained AudioObjectPropertyListenerBlock
    int16_t ring[REMOTERS_AUDIO_RING_CAPACITY];
    size_t head;
    size_t count;
} RemotersMacosAudioPlayer;

typedef void (*RemotersMacosAudioCallback)(void *ctx, const int16_t *samples, size_t sample_count);

static AudioObjectPropertyAddress default_output_device_property_address(void) {
    AudioObjectPropertyAddress addr = {
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    return addr;
}

static bool player_is_closing(RemotersMacosAudioPlayer *player) {
    pthread_mutex_lock(&player->lock);
    const bool closing = player->closing;
    pthread_mutex_unlock(&player->lock);
    return closing;
}

static void player_output_callback(
    void *user_data,
    AudioQueueRef queue,
    AudioQueueBufferRef buffer
) {
    RemotersMacosAudioPlayer *player = (RemotersMacosAudioPlayer *)user_data;
    if (!player || !buffer) {
        return;
    }

    const size_t capacity_samples = buffer->mAudioDataBytesCapacity / sizeof(int16_t);
    int16_t *dst = (int16_t *)buffer->mAudioData;

    pthread_mutex_lock(&player->lock);
    if (player->closing || player->stopping_queue) {
        pthread_mutex_unlock(&player->lock);
        return;
    }

    const size_t to_copy = player->count < capacity_samples ? player->count : capacity_samples;
    if (to_copy > 0) {
        const size_t first = REMOTERS_AUDIO_RING_CAPACITY - player->head;
        if (to_copy <= first) {
            memcpy(dst, player->ring + player->head, to_copy * sizeof(int16_t));
        } else {
            memcpy(dst, player->ring + player->head, first * sizeof(int16_t));
            memcpy(dst + first, player->ring, (to_copy - first) * sizeof(int16_t));
        }
        player->head = (player->head + to_copy) % REMOTERS_AUDIO_RING_CAPACITY;
        player->count -= to_copy;
    }
    pthread_mutex_unlock(&player->lock);

    if (to_copy < capacity_samples) {
        memset(dst + to_copy, 0, (capacity_samples - to_copy) * sizeof(int16_t));
    }
    buffer->mAudioDataByteSize = (UInt32)(capacity_samples * sizeof(int16_t));
    AudioQueueEnqueueBuffer(queue, buffer, 0, NULL);
}

static void player_on_queue_stopped_on_queue(
    RemotersMacosAudioPlayer *player,
    AudioQueueRef stopped_queue
);

static void player_is_running_listener(
    void *user_data,
    AudioQueueRef queue,
    AudioQueuePropertyID prop_id
) {
    (void)prop_id;
    RemotersMacosAudioPlayer *player = (RemotersMacosAudioPlayer *)user_data;
    if (!player || !queue || !player->follow_default_device || !player->control_queue) {
        return;
    }
    UInt32 is_running = 0;
    UInt32 size = sizeof(is_running);
    if (AudioQueueGetProperty(queue, kAudioQueueProperty_IsRunning, &is_running, &size) != noErr ||
        is_running != 0) {
        return;
    }
    pthread_mutex_lock(&player->lock);
    const bool ignore = player->closing || player->stopping_queue;
    pthread_mutex_unlock(&player->lock);
    if (ignore) {
        return;
    }
    dispatch_queue_t cq = (__bridge dispatch_queue_t)player->control_queue;
    dispatch_async(cq, ^{
        player_on_queue_stopped_on_queue(player, queue);
    });
}

static void player_cancel_retry_timer_on_queue(RemotersMacosAudioPlayer *player) {
    if (!player || !player->retry_timer) {
        return;
    }
    dispatch_source_t timer = (__bridge_transfer dispatch_source_t)player->retry_timer;
    player->retry_timer = NULL;
    dispatch_source_cancel(timer);
}

static void player_dispose_queue_on_queue(RemotersMacosAudioPlayer *player) {
    if (!player || !player->queue) {
        return;
    }
    AudioQueueRef q = player->queue;
    player->queue = NULL;
    memset(player->buffers, 0, sizeof(player->buffers));

    pthread_mutex_lock(&player->lock);
    player->stopping_queue = true;
    pthread_mutex_unlock(&player->lock);

    if (player->follow_default_device) {
        AudioQueueRemovePropertyListener(
            q,
            kAudioQueueProperty_IsRunning,
            player_is_running_listener,
            player
        );
    }
    AudioQueueStop(q, true);
    AudioQueueDispose(q, true);

    pthread_mutex_lock(&player->lock);
    player->stopping_queue = false;
    pthread_mutex_unlock(&player->lock);
}

static OSStatus player_create_and_start_queue(
    RemotersMacosAudioPlayer *player,
    const char *device_uid
) {
    AudioStreamBasicDescription fmt;
    memset(&fmt, 0, sizeof(fmt));
    fmt.mSampleRate = (Float64)REMOTERS_AUDIO_SAMPLE_RATE;
    fmt.mFormatID = kAudioFormatLinearPCM;
    fmt.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
    fmt.mBitsPerChannel = 16;
    fmt.mChannelsPerFrame = REMOTERS_AUDIO_CHANNELS;
    fmt.mBytesPerFrame = sizeof(int16_t) * REMOTERS_AUDIO_CHANNELS;
    fmt.mFramesPerPacket = 1;
    fmt.mBytesPerPacket = fmt.mBytesPerFrame;

    AudioQueueRef q = NULL;
    OSStatus status = AudioQueueNewOutput(
        &fmt,
        player_output_callback,
        player,
        NULL,
        NULL,
        0,
        &q
    );
    if (status != noErr || !q) {
        return status != noErr ? status : -1;
    }

    if (device_uid && device_uid[0] != '\0') {
        CFStringRef uid_ref = CFStringCreateWithCString(
            kCFAllocatorDefault,
            device_uid,
            kCFStringEncodingUTF8
        );
        if (!uid_ref) {
            AudioQueueDispose(q, true);
            return -1;
        }
        status = AudioQueueSetProperty(
            q,
            kAudioQueueProperty_CurrentDevice,
            &uid_ref,
            sizeof(uid_ref)
        );
        CFRelease(uid_ref);
        if (status != noErr) {
            AudioQueueDispose(q, true);
            return status;
        }
    }

    bool registered_is_running = false;
    if (player->follow_default_device) {
        if (AudioQueueAddPropertyListener(
                q,
                kAudioQueueProperty_IsRunning,
                player_is_running_listener,
                player) == noErr) {
            registered_is_running = true;
        }
    }

    AudioQueueBufferRef bufs[REMOTERS_AUDIO_NUM_BUFFERS];
    memset(bufs, 0, sizeof(bufs));
    const UInt32 buffer_bytes = REMOTERS_AUDIO_BUFFER_SAMPLES * (UInt32)sizeof(int16_t);
    for (int i = 0; i < REMOTERS_AUDIO_NUM_BUFFERS; ++i) {
        status = AudioQueueAllocateBuffer(q, buffer_bytes, &bufs[i]);
        if (status != noErr || !bufs[i]) {
            if (registered_is_running) {
                AudioQueueRemovePropertyListener(
                    q,
                    kAudioQueueProperty_IsRunning,
                    player_is_running_listener,
                    player
                );
            }
            AudioQueueDispose(q, true);
            return status != noErr ? status : -1;
        }
        memset(bufs[i]->mAudioData, 0, buffer_bytes);
        bufs[i]->mAudioDataByteSize = buffer_bytes;
        status = AudioQueueEnqueueBuffer(q, bufs[i], 0, NULL);
        if (status != noErr) {
            if (registered_is_running) {
                AudioQueueRemovePropertyListener(
                    q,
                    kAudioQueueProperty_IsRunning,
                    player_is_running_listener,
                    player
                );
            }
            AudioQueueDispose(q, true);
            return status;
        }
    }

    // Drop any stale buffered samples from a silent/disconnected period before starting.
    pthread_mutex_lock(&player->lock);
    player->head = 0;
    player->count = 0;
    pthread_mutex_unlock(&player->lock);

    status = AudioQueueStart(q, NULL);
    if (status != noErr) {
        if (registered_is_running) {
            AudioQueueRemovePropertyListener(
                q,
                kAudioQueueProperty_IsRunning,
                player_is_running_listener,
                player
            );
        }
        AudioQueueDispose(q, true);
        return status;
    }

    player->queue = q;
    memcpy(player->buffers, bufs, sizeof(bufs));
    return noErr;
}

static void player_start_or_schedule_retry_on_queue(
    RemotersMacosAudioPlayer *player,
    const char *reason
);

static void player_schedule_retry_on_queue(RemotersMacosAudioPlayer *player) {
    static const uint64_t kRetryDelaysSec[] = {1, 2, 4, 8};
    const uint32_t kMaxRetries =
        (uint32_t)(sizeof(kRetryDelaysSec) / sizeof(kRetryDelaysSec[0]));

    player_cancel_retry_timer_on_queue(player);
    if (!player || player->destroyed || player_is_closing(player) || !player->control_queue) {
        return;
    }
    if (player->retry_attempt >= kMaxRetries) {
        fprintf(
            stderr,
            "[remoters:audio] macOS audio output unavailable after %u retries; waiting for default output device change.\n",
            kMaxRetries
        );
        return;
    }

    const uint64_t delay_sec = kRetryDelaysSec[player->retry_attempt];
    player->retry_attempt += 1;

    dispatch_queue_t cq = (__bridge dispatch_queue_t)player->control_queue;
    dispatch_source_t timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, cq);
    if (!timer) {
        return;
    }
    // Capture raw non-owning pointer so the event handler block does not form a retain cycle.
    const void *timer_token = (__bridge void *)timer;
    dispatch_source_set_timer(
        timer,
        dispatch_time(DISPATCH_TIME_NOW, (int64_t)(delay_sec * NSEC_PER_SEC)),
        DISPATCH_TIME_FOREVER,
        (uint64_t)(100 * NSEC_PER_MSEC)
    );
    dispatch_source_set_event_handler(timer, ^{
        if (player->destroyed || player_is_closing(player)) {
            return;
        }
        if (player->retry_timer != timer_token) {
            return;
        }
        player_cancel_retry_timer_on_queue(player);
        player_start_or_schedule_retry_on_queue(player, "retry");
    });
    player->retry_timer = (__bridge_retained void *)timer;
    dispatch_resume(timer);
}

static void player_start_or_schedule_retry_on_queue(
    RemotersMacosAudioPlayer *player,
    const char *reason
) {
    if (!player || player->destroyed || player_is_closing(player)) {
        return;
    }
    player_dispose_queue_on_queue(player);
    const OSStatus status = player_create_and_start_queue(player, NULL);
    if (status == noErr) {
        if (player->last_start_error != noErr) {
            fprintf(
                stderr,
                "[remoters:audio] macOS default audio output recovered (%s).\n",
                reason ? reason : "unknown"
            );
        }
        player->last_start_error = noErr;
        player->queue_started_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        player_cancel_retry_timer_on_queue(player);
        return;
    }
    if (player->last_start_error != status || player->retry_attempt == 0) {
        fprintf(
            stderr,
            "[remoters:audio] macOS AudioQueueStart failed (%s, OSStatus=%d); scheduling recovery retry.\n",
            reason ? reason : "unknown",
            (int)status
        );
    }
    player->last_start_error = status;
    player_schedule_retry_on_queue(player);
}

static void player_on_default_device_changed_on_queue(RemotersMacosAudioPlayer *player) {
    if (!player || player->destroyed || player_is_closing(player)) {
        return;
    }
    // Reset backoff immediately when the user switches or plugs/unplugs the default output device.
    player->retry_attempt = 0;
    player_cancel_retry_timer_on_queue(player);
    player_start_or_schedule_retry_on_queue(player, "default-device-changed");
}

static void player_on_queue_stopped_on_queue(
    RemotersMacosAudioPlayer *player,
    AudioQueueRef stopped_queue
) {
    if (!player || player->destroyed || player_is_closing(player)) {
        return;
    }
    if (!player->queue || player->queue != stopped_queue) {
        return;
    }
    UInt32 is_running = 0;
    UInt32 size = sizeof(is_running);
    if (AudioQueueGetProperty(player->queue, kAudioQueueProperty_IsRunning, &is_running, &size) ==
            noErr &&
        is_running != 0) {
        return;
    }
    const uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    const bool was_stable =
        player->queue_started_ns != 0 &&
        now_ns >= player->queue_started_ns &&
        (now_ns - player->queue_started_ns) >= REMOTERS_AUDIO_STABLE_UPTIME_NS;

    player_dispose_queue_on_queue(player);
    if (was_stable) {
        player->retry_attempt = 0;
        player_cancel_retry_timer_on_queue(player);
        player_start_or_schedule_retry_on_queue(player, "queue-stopped");
    } else {
        // Queue stopped shortly after starting (flapping/sleeping device); back off instead
        // of tight-looping AudioQueue recreation.
        player_schedule_retry_on_queue(player);
    }
}

void *remoters_macos_audio_player_create_for_device(const char *device_uid) {
    RemotersMacosAudioPlayer *player =
        (RemotersMacosAudioPlayer *)calloc(1, sizeof(RemotersMacosAudioPlayer));
    if (!player) {
        return NULL;
    }
    if (pthread_mutex_init(&player->lock, NULL) != 0) {
        free(player);
        return NULL;
    }

    const bool explicit_device = (device_uid != NULL && device_uid[0] != '\0');
    if (explicit_device) {
        player->follow_default_device = false;
        const OSStatus status = player_create_and_start_queue(player, device_uid);
        if (status != noErr) {
            pthread_mutex_destroy(&player->lock);
            free(player);
            return NULL;
        }
        return player;
    }

    // Default system output mode: always return a valid handle with live ring buffer,
    // default-output hot-plug listener, and bounded auto-recovery retries.
    player->follow_default_device = true;
    dispatch_queue_t cq =
        dispatch_queue_create("com.remoters.macos-audio-player", DISPATCH_QUEUE_SERIAL);
    if (!cq) {
        pthread_mutex_destroy(&player->lock);
        free(player);
        return NULL;
    }
    player->control_queue = (__bridge_retained void *)cq;

    AudioObjectPropertyAddress default_out_addr = default_output_device_property_address();
    AudioObjectPropertyListenerBlock listener_block =
        ^(UInt32 inNumberAddresses, const AudioObjectPropertyAddress *inAddresses) {
            (void)inNumberAddresses;
            (void)inAddresses;
            player_on_default_device_changed_on_queue(player);
        };
    AudioObjectPropertyListenerBlock copied_block = [listener_block copy];
    if (copied_block) {
        const OSStatus reg_status = AudioObjectAddPropertyListenerBlock(
            kAudioObjectSystemObject,
            &default_out_addr,
            cq,
            copied_block
        );
        if (reg_status == noErr) {
            player->device_listener_block = (__bridge_retained void *)copied_block;
            player->has_device_listener = true;
        }
    }

    dispatch_sync(cq, ^{
        if (!player->queue) {
            player_start_or_schedule_retry_on_queue(player, "initial");
        }
    });

    return player;
}

void *remoters_macos_audio_player_create(void) {
    return remoters_macos_audio_player_create_for_device(NULL);
}

void remoters_macos_audio_player_simulate_device_change(void *ptr) {
    if (!ptr) {
        return;
    }
    RemotersMacosAudioPlayer *player = (RemotersMacosAudioPlayer *)ptr;
    if (!player->follow_default_device || !player->control_queue || player_is_closing(player)) {
        return;
    }
    dispatch_queue_t cq = (__bridge dispatch_queue_t)player->control_queue;
    dispatch_async(cq, ^{
        player_on_default_device_changed_on_queue(player);
    });
}

void remoters_macos_audio_player_push(void *ptr, const int16_t *samples, size_t sample_count) {
    if (!ptr || !samples || sample_count < 2) {
        return;
    }
    // Keep stereo frame alignment.
    sample_count &= ~(size_t)1;

    RemotersMacosAudioPlayer *player = (RemotersMacosAudioPlayer *)ptr;
    pthread_mutex_lock(&player->lock);
    if (player->closing) {
        pthread_mutex_unlock(&player->lock);
        return;
    }

    if (sample_count >= REMOTERS_AUDIO_MAX_SAMPLES) {
        const size_t keep = REMOTERS_AUDIO_TARGET_SAMPLES & ~(size_t)1;
        samples += (sample_count - keep);
        sample_count = keep;
        player->head = 0;
        player->count = 0;
    } else if (player->count + sample_count > REMOTERS_AUDIO_MAX_SAMPLES) {
        size_t desired_existing = 0;
        if (sample_count < REMOTERS_AUDIO_TARGET_SAMPLES) {
            desired_existing = (REMOTERS_AUDIO_TARGET_SAMPLES - sample_count) & ~(size_t)1;
        }
        if (player->count > desired_existing) {
            const size_t drop = (player->count - desired_existing) & ~(size_t)1;
            player->head = (player->head + drop) % REMOTERS_AUDIO_RING_CAPACITY;
            player->count -= drop;
        }
    }

    if (player->count + sample_count > REMOTERS_AUDIO_RING_CAPACITY) {
        const size_t drop =
            (player->count + sample_count - REMOTERS_AUDIO_RING_CAPACITY + 1) & ~(size_t)1;
        const size_t actual_drop = drop < player->count ? drop : player->count;
        player->head = (player->head + actual_drop) % REMOTERS_AUDIO_RING_CAPACITY;
        player->count -= actual_drop;
    }

    const size_t write_pos = (player->head + player->count) % REMOTERS_AUDIO_RING_CAPACITY;
    const size_t first = REMOTERS_AUDIO_RING_CAPACITY - write_pos;
    if (sample_count <= first) {
        memcpy(player->ring + write_pos, samples, sample_count * sizeof(int16_t));
    } else {
        memcpy(player->ring + write_pos, samples, first * sizeof(int16_t));
        memcpy(player->ring, samples + first, (sample_count - first) * sizeof(int16_t));
    }
    player->count += sample_count;
    pthread_mutex_unlock(&player->lock);
}

void remoters_macos_audio_player_destroy(void *ptr) {
    if (!ptr) {
        return;
    }
    RemotersMacosAudioPlayer *player = (RemotersMacosAudioPlayer *)ptr;

    // Step 1: Signal closing under leaf lock so output callbacks and listeners bail immediately.
    pthread_mutex_lock(&player->lock);
    player->closing = true;
    pthread_mutex_unlock(&player->lock);

    if (player->control_queue) {
        dispatch_queue_t cq = (__bridge dispatch_queue_t)player->control_queue;

        // Step 2: Unregister HAL default-output listener before draining `control_queue`.
        if (player->has_device_listener && player->device_listener_block) {
            AudioObjectPropertyAddress default_out_addr = default_output_device_property_address();
            AudioObjectPropertyListenerBlock blk =
                (__bridge AudioObjectPropertyListenerBlock)player->device_listener_block;
            AudioObjectRemovePropertyListenerBlock(
                kAudioObjectSystemObject,
                &default_out_addr,
                cq,
                blk
            );
            player->has_device_listener = false;
        }

        // Step 3: Drain `control_queue`, cancel any retry timer, and synchronously stop+dispose
        // the AudioQueue (joining any in-flight AudioQueue callbacks & property listeners).
        dispatch_sync(cq, ^{
            player->destroyed = true;
            player_cancel_retry_timer_on_queue(player);
            player_dispose_queue_on_queue(player);
        });

        // Step 4: Drain any `dispatch_async` submitted by `player_is_running_listener` just before
        // `AudioQueueDispose` returned. After this barrier, zero blocks or callbacks remain.
        dispatch_sync(cq, ^{});

        if (player->device_listener_block) {
            AudioObjectPropertyListenerBlock blk =
                (__bridge_transfer AudioObjectPropertyListenerBlock)player->device_listener_block;
            player->device_listener_block = NULL;
            (void)blk;
        }
        dispatch_queue_t owned_cq = (__bridge_transfer dispatch_queue_t)player->control_queue;
        player->control_queue = NULL;
        (void)owned_cq;
    } else if (player->queue) {
        AudioQueueStop(player->queue, true);
        AudioQueueDispose(player->queue, true);
        player->queue = NULL;
    }

    pthread_mutex_destroy(&player->lock);
    free(player);
}

static inline int16_t float_to_i16(float value) {
    if (!(value == value)) {
        return 0;
    }
    if (value >= 1.0f) {
        return 32767;
    }
    if (value <= -1.0f) {
        return -32768;
    }
    const long rounded = lrintf(value * 32767.0f);
    if (rounded > 32767) {
        return 32767;
    }
    if (rounded < -32768) {
        return -32768;
    }
    return (int16_t)rounded;
}

static inline float read_normalized_sample(
    const AudioBufferList *abl,
    bool is_float,
    bool is_planar,
    uint32_t channels,
    size_t frame,
    uint32_t channel
) {
    const uint32_t ch = channel < channels ? channel : 0;
    if (is_planar) {
        if (ch >= abl->mNumberBuffers || !abl->mBuffers[ch].mData) {
            return 0.0f;
        }
        if (is_float) {
            const float *samples = (const float *)abl->mBuffers[ch].mData;
            return samples[frame];
        } else {
            const int16_t *samples = (const int16_t *)abl->mBuffers[ch].mData;
            return (float)samples[frame] / 32768.0f;
        }
    } else {
        if (abl->mNumberBuffers == 0 || !abl->mBuffers[0].mData) {
            return 0.0f;
        }
        const size_t idx = frame * (size_t)channels + (size_t)ch;
        if (is_float) {
            const float *samples = (const float *)abl->mBuffers[0].mData;
            return samples[idx];
        } else {
            const int16_t *samples = (const int16_t *)abl->mBuffers[0].mData;
            return (float)samples[idx] / 32768.0f;
        }
    }
}

bool remoters_macos_extract_audio(
    CMSampleBufferRef sample_buffer,
    RemotersMacosAudioCallback callback,
    void *ctx
) {
    if (!sample_buffer || !callback) {
        return false;
    }
    if (!CMSampleBufferIsValid(sample_buffer) || !CMSampleBufferDataIsReady(sample_buffer)) {
        return false;
    }

    CMFormatDescriptionRef fmt_desc = CMSampleBufferGetFormatDescription(sample_buffer);
    if (!fmt_desc) {
        return false;
    }
    const AudioStreamBasicDescription *asbd =
        CMAudioFormatDescriptionGetStreamBasicDescription(fmt_desc);
    if (!asbd || asbd->mFormatID != kAudioFormatLinearPCM || asbd->mChannelsPerFrame == 0 ||
        asbd->mSampleRate <= 0.0) {
        return false;
    }
    if ((asbd->mFormatFlags & kAudioFormatFlagIsBigEndian) != 0) {
        return false;
    }

    const bool is_float =
        (asbd->mFormatFlags & kAudioFormatFlagIsFloat) != 0 && asbd->mBitsPerChannel == 32;
    const bool is_int16 =
        (asbd->mFormatFlags & kAudioFormatFlagIsSignedInteger) != 0 && asbd->mBitsPerChannel == 16;
    if (!is_float && !is_int16) {
        return false;
    }

    size_t abl_size = 0;
    OSStatus status = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sample_buffer,
        &abl_size,
        NULL,
        0,
        NULL,
        NULL,
        0,
        NULL
    );
    if (status != noErr || abl_size < sizeof(AudioBufferList)) {
        return false;
    }

    uint8_t stack_abl[512];
    AudioBufferList *abl = (AudioBufferList *)stack_abl;
    bool heap_abl = false;
    if (abl_size > sizeof(stack_abl)) {
        abl = (AudioBufferList *)malloc(abl_size);
        if (!abl) {
            return false;
        }
        heap_abl = true;
    }

    CMBlockBufferRef block_buffer = NULL;
    status = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sample_buffer,
        &abl_size,
        abl,
        abl_size,
        kCFAllocatorDefault,
        kCFAllocatorDefault,
        kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
        &block_buffer
    );
    if (status != noErr || abl->mNumberBuffers == 0) {
        if (block_buffer) {
            CFRelease(block_buffer);
        }
        if (heap_abl) {
            free(abl);
        }
        return false;
    }

    const uint32_t channels = asbd->mChannelsPerFrame;
    const bool is_planar =
        (asbd->mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0 || abl->mNumberBuffers > 1;
    const size_t bytes_per_sample = is_float ? sizeof(float) : sizeof(int16_t);
    size_t in_frames = 0;
    if (is_planar) {
        in_frames = abl->mBuffers[0].mDataByteSize / bytes_per_sample;
        for (UInt32 b = 1; b < abl->mNumberBuffers; ++b) {
            const size_t ch_frames = abl->mBuffers[b].mDataByteSize / bytes_per_sample;
            if (ch_frames < in_frames) {
                in_frames = ch_frames;
            }
        }
    } else {
        in_frames = abl->mBuffers[0].mDataByteSize / (bytes_per_sample * (size_t)channels);
    }

    if (in_frames == 0) {
        if (block_buffer) {
            CFRelease(block_buffer);
        }
        if (heap_abl) {
            free(abl);
        }
        return true;
    }

    const bool same_rate = fabs(asbd->mSampleRate - (double)REMOTERS_AUDIO_SAMPLE_RATE) < 1.0;
    size_t out_frames = in_frames;
    if (!same_rate) {
        const long long scaled =
            llround((double)in_frames * (double)REMOTERS_AUDIO_SAMPLE_RATE / asbd->mSampleRate);
        out_frames = scaled > 0 ? (size_t)scaled : 1;
    }

    int16_t stack_pcm[4096];
    int16_t *out_pcm = stack_pcm;
    bool heap_pcm = false;
    const size_t out_samples = out_frames * REMOTERS_AUDIO_CHANNELS;
    if (out_samples > (sizeof(stack_pcm) / sizeof(stack_pcm[0]))) {
        out_pcm = (int16_t *)malloc(out_samples * sizeof(int16_t));
        if (!out_pcm) {
            if (block_buffer) {
                CFRelease(block_buffer);
            }
            if (heap_abl) {
                free(abl);
            }
            return false;
        }
        heap_pcm = true;
    }

    if (same_rate && !is_planar && is_int16 && channels == 2 && abl->mBuffers[0].mData) {
        memcpy(out_pcm, abl->mBuffers[0].mData, out_samples * sizeof(int16_t));
    } else if (same_rate) {
        const uint32_t right_ch = channels >= 2 ? 1 : 0;
        for (size_t f = 0; f < in_frames; ++f) {
            const float l = read_normalized_sample(abl, is_float, is_planar, channels, f, 0);
            const float r = read_normalized_sample(abl, is_float, is_planar, channels, f, right_ch);
            out_pcm[f * 2] = float_to_i16(l);
            out_pcm[f * 2 + 1] = float_to_i16(r);
        }
    } else {
        const uint32_t right_ch = channels >= 2 ? 1 : 0;
        const double ratio = asbd->mSampleRate / (double)REMOTERS_AUDIO_SAMPLE_RATE;
        for (size_t f = 0; f < out_frames; ++f) {
            const double pos = (double)f * ratio;
            size_t idx0 = (size_t)pos;
            if (idx0 >= in_frames) {
                idx0 = in_frames - 1;
            }
            const size_t idx1 = (idx0 + 1 < in_frames) ? (idx0 + 1) : idx0;
            const float frac = (float)(pos - (double)idx0);

            const float l0 = read_normalized_sample(abl, is_float, is_planar, channels, idx0, 0);
            const float l1 = read_normalized_sample(abl, is_float, is_planar, channels, idx1, 0);
            const float r0 =
                read_normalized_sample(abl, is_float, is_planar, channels, idx0, right_ch);
            const float r1 =
                read_normalized_sample(abl, is_float, is_planar, channels, idx1, right_ch);

            out_pcm[f * 2] = float_to_i16(l0 + (l1 - l0) * frac);
            out_pcm[f * 2 + 1] = float_to_i16(r0 + (r1 - r0) * frac);
        }
    }

    callback(ctx, out_pcm, out_samples);

    if (heap_pcm) {
        free(out_pcm);
    }
    if (block_buffer) {
        CFRelease(block_buffer);
    }
    if (heap_abl) {
        free(abl);
    }
    return true;
}

typedef void (*RemotersMacosAudioDeviceCallback)(void *ctx, const char *uid, const char *name);

static bool device_has_output_channels(AudioDeviceID device_id) {
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyStreamConfiguration,
        kAudioDevicePropertyScopeOutput,
        kAudioObjectPropertyElementMain,
    };
    UInt32 data_size = 0;
    if (AudioObjectGetPropertyDataSize(device_id, &addr, 0, NULL, &data_size) != noErr ||
        data_size < sizeof(AudioBufferList)) {
        return false;
    }
    AudioBufferList *list = (AudioBufferList *)malloc(data_size);
    if (!list) {
        return false;
    }
    UInt32 total_channels = 0;
    if (AudioObjectGetPropertyData(device_id, &addr, 0, NULL, &data_size, list) == noErr) {
        for (UInt32 i = 0; i < list->mNumberBuffers; ++i) {
            total_channels += list->mBuffers[i].mNumberChannels;
        }
    }
    free(list);
    return total_channels > 0;
}

static bool copy_device_cfstring(
    AudioDeviceID device_id,
    AudioObjectPropertySelector selector,
    char *buf,
    size_t buf_len
) {
    if (!buf || buf_len == 0) {
        return false;
    }
    buf[0] = '\0';
    AudioObjectPropertyAddress addr = {
        selector,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    CFStringRef str = NULL;
    UInt32 size = sizeof(str);
    if (AudioObjectGetPropertyData(device_id, &addr, 0, NULL, &size, &str) != noErr || !str) {
        return false;
    }
    const bool ok = CFStringGetCString(str, buf, (CFIndex)buf_len, kCFStringEncodingUTF8);
    CFRelease(str);
    return ok && buf[0] != '\0';
}

void remoters_macos_list_output_devices(RemotersMacosAudioDeviceCallback callback, void *ctx) {
    if (!callback) {
        return;
    }
    AudioObjectPropertyAddress addr = {
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    UInt32 data_size = 0;
    if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &addr, 0, NULL, &data_size) !=
            noErr ||
        data_size < sizeof(AudioDeviceID)) {
        return;
    }
    const size_t count = data_size / sizeof(AudioDeviceID);
    AudioDeviceID *devices = (AudioDeviceID *)malloc(data_size);
    if (!devices) {
        return;
    }
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, NULL, &data_size, devices) ==
        noErr) {
        char uid_buf[512];
        char name_buf[512];
        for (size_t i = 0; i < count; ++i) {
            if (!device_has_output_channels(devices[i])) {
                continue;
            }
            if (!copy_device_cfstring(
                    devices[i], kAudioDevicePropertyDeviceUID, uid_buf, sizeof(uid_buf))) {
                continue;
            }
            if (!copy_device_cfstring(
                    devices[i], kAudioObjectPropertyName, name_buf, sizeof(name_buf))) {
                strncpy(name_buf, uid_buf, sizeof(name_buf) - 1);
                name_buf[sizeof(name_buf) - 1] = '\0';
            }
            callback(ctx, uid_buf, name_buf);
        }
    }
    free(devices);
}

typedef struct {
    AudioQueueRef queue;
    AudioQueueBufferRef buffers[REMOTERS_MIC_NUM_BUFFERS];
    pthread_mutex_t lock;
    bool closing;
    RemotersMacosAudioCallback callback;
    void *ctx;
} RemotersMacosMicCapture;

static void mic_input_callback(
    void *user_data,
    AudioQueueRef queue,
    AudioQueueBufferRef buffer,
    const AudioTimeStamp *start_time,
    UInt32 num_packet_desc,
    const AudioStreamPacketDescription *packet_desc
) {
    (void)start_time;
    (void)num_packet_desc;
    (void)packet_desc;
    RemotersMacosMicCapture *cap = (RemotersMacosMicCapture *)user_data;
    if (!cap || !buffer) {
        return;
    }

    pthread_mutex_lock(&cap->lock);
    const bool closing = cap->closing;
    RemotersMacosAudioCallback cb = cap->callback;
    void *cb_ctx = cap->ctx;
    pthread_mutex_unlock(&cap->lock);
    if (closing) {
        return;
    }

    const size_t sample_count = buffer->mAudioDataByteSize / sizeof(int16_t);
    if (sample_count > 0 && buffer->mAudioData && cb) {
        cb(cb_ctx, (const int16_t *)buffer->mAudioData, sample_count);
    }

    pthread_mutex_lock(&cap->lock);
    const bool still_open = !cap->closing;
    pthread_mutex_unlock(&cap->lock);
    if (still_open) {
        AudioQueueEnqueueBuffer(queue, buffer, 0, NULL);
    }
}

static bool has_default_input_device(void) {
    AudioObjectPropertyAddress addr = {
        kAudioHardwarePropertyDefaultInputDevice,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    AudioDeviceID device_id = kAudioObjectUnknown;
    UInt32 size = sizeof(device_id);
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, NULL, &size, &device_id) !=
        noErr) {
        return false;
    }
    return device_id != kAudioObjectUnknown;
}

static int32_t check_macos_mic_permission(void) {
    @autoreleasepool {
        AVAuthorizationStatus status =
            [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
        if (status == AVAuthorizationStatusAuthorized) {
            return REMOTERS_MIC_OK;
        }
        if (status == AVAuthorizationStatusDenied || status == AVAuthorizationStatusRestricted) {
            return REMOTERS_MIC_ERR_PERMISSION_DENIED;
        }
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block BOOL granted = NO;
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio
                                 completionHandler:^(BOOL ok) {
                                     granted = ok;
                                     dispatch_semaphore_signal(sem);
                                 }];
        const dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, 30LL * NSEC_PER_SEC);
        const long waited = dispatch_semaphore_wait(sem, deadline);
        if (waited != 0 || !granted) {
            return REMOTERS_MIC_ERR_PERMISSION_DENIED;
        }
        return REMOTERS_MIC_OK;
    }
}

void *remoters_macos_mic_capture_start(
    RemotersMacosAudioCallback callback,
    void *ctx,
    int32_t *out_error
) {
    if (out_error) {
        *out_error = REMOTERS_MIC_ERR_FAILED;
    }
    if (!callback) {
        return NULL;
    }

    const int32_t perm = check_macos_mic_permission();
    if (perm != REMOTERS_MIC_OK) {
        if (out_error) {
            *out_error = perm;
        }
        return NULL;
    }
    if (!has_default_input_device()) {
        if (out_error) {
            *out_error = REMOTERS_MIC_ERR_NO_DEVICE;
        }
        return NULL;
    }

    RemotersMacosMicCapture *cap =
        (RemotersMacosMicCapture *)calloc(1, sizeof(RemotersMacosMicCapture));
    if (!cap) {
        return NULL;
    }
    if (pthread_mutex_init(&cap->lock, NULL) != 0) {
        free(cap);
        return NULL;
    }
    cap->callback = callback;
    cap->ctx = ctx;

    AudioStreamBasicDescription fmt;
    memset(&fmt, 0, sizeof(fmt));
    fmt.mSampleRate = (Float64)REMOTERS_AUDIO_SAMPLE_RATE;
    fmt.mFormatID = kAudioFormatLinearPCM;
    fmt.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
    fmt.mBitsPerChannel = 16;
    fmt.mChannelsPerFrame = REMOTERS_MIC_CHANNELS;
    fmt.mBytesPerFrame = sizeof(int16_t) * REMOTERS_MIC_CHANNELS;
    fmt.mFramesPerPacket = 1;
    fmt.mBytesPerPacket = fmt.mBytesPerFrame;

    OSStatus status = AudioQueueNewInput(
        &fmt,
        mic_input_callback,
        cap,
        NULL,
        NULL,
        0,
        &cap->queue
    );
    if (status != noErr || !cap->queue) {
        pthread_mutex_destroy(&cap->lock);
        free(cap);
        return NULL;
    }

    const UInt32 buffer_bytes =
        REMOTERS_MIC_BUFFER_FRAMES * REMOTERS_MIC_CHANNELS * (UInt32)sizeof(int16_t);
    for (int i = 0; i < REMOTERS_MIC_NUM_BUFFERS; ++i) {
        status = AudioQueueAllocateBuffer(cap->queue, buffer_bytes, &cap->buffers[i]);
        if (status != noErr || !cap->buffers[i]) {
            AudioQueueDispose(cap->queue, true);
            pthread_mutex_destroy(&cap->lock);
            free(cap);
            return NULL;
        }
        status = AudioQueueEnqueueBuffer(cap->queue, cap->buffers[i], 0, NULL);
        if (status != noErr) {
            AudioQueueDispose(cap->queue, true);
            pthread_mutex_destroy(&cap->lock);
            free(cap);
            return NULL;
        }
    }

    status = AudioQueueStart(cap->queue, NULL);
    if (status != noErr) {
        AudioQueueDispose(cap->queue, true);
        pthread_mutex_destroy(&cap->lock);
        free(cap);
        return NULL;
    }

    if (out_error) {
        *out_error = REMOTERS_MIC_OK;
    }
    return cap;
}

void remoters_macos_mic_capture_stop(void *ptr) {
    if (!ptr) {
        return;
    }
    RemotersMacosMicCapture *cap = (RemotersMacosMicCapture *)ptr;
    pthread_mutex_lock(&cap->lock);
    cap->closing = true;
    pthread_mutex_unlock(&cap->lock);

    if (cap->queue) {
        AudioQueueStop(cap->queue, true);
        AudioQueueDispose(cap->queue, true);
        cap->queue = NULL;
    }
    pthread_mutex_destroy(&cap->lock);
    free(cap);
}
