import { router } from '@inertiajs/react';
import { useCallback, useEffect, useRef, useState } from 'react';

export type LivePollState = 'idle' | 'live' | 'syncing' | 'reconnecting';

interface Cancelable {
    cancel: () => void;
}

interface UseLivePollOptions {
    enabled: boolean;
    only: string[];
    intervalMs: number;
    requestTimeoutMs?: number;
    baseBackoffMs?: number;
    maxBackoffMs?: number;
}

export interface LivePollHandle {
    state: LivePollState;
    attempt: number;
    nextRetrySec: number;
    lastSyncedAt: Date | null;
    lastError: string | null;
    reconnectNow: () => void;
}

const DEFAULT_REQUEST_TIMEOUT_MS = 15_000;
const DEFAULT_BASE_BACKOFF_MS = 2_000;
const DEFAULT_MAX_BACKOFF_MS = 30_000;

export function useLivePoll({
    enabled,
    only,
    intervalMs,
    requestTimeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
    baseBackoffMs = DEFAULT_BASE_BACKOFF_MS,
    maxBackoffMs = DEFAULT_MAX_BACKOFF_MS,
}: UseLivePollOptions): LivePollHandle {
    const [state, setState] = useState<LivePollState>(enabled ? 'live' : 'idle');
    const [attempt, setAttempt] = useState(0);
    const [nextRetrySec, setNextRetrySec] = useState(0);
    const [lastSyncedAt, setLastSyncedAt] = useState<Date | null>(null);
    const [lastError, setLastError] = useState<string | null>(null);

    const onlyRef = useRef(only);
    onlyRef.current = only;
    const enabledRef = useRef(enabled);
    enabledRef.current = enabled;
    const intervalRef = useRef(intervalMs);
    intervalRef.current = intervalMs;

    const seqRef = useRef(0);
    const attemptRef = useRef(0);
    const retryAtRef = useRef<number | null>(null);
    const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const watchdogRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const cancelRef = useRef<Cancelable | null>(null);
    const unmountedRef = useRef(false);

    const clearTimers = useCallback(() => {
        if (timerRef.current !== null) {
            clearTimeout(timerRef.current);
            timerRef.current = null;
        }
        if (watchdogRef.current !== null) {
            clearTimeout(watchdogRef.current);
            watchdogRef.current = null;
        }
    }, []);

    const abortInFlight = useCallback(() => {
        const current = cancelRef.current;
        cancelRef.current = null;
        if (current) {
            current.cancel();
        }
    }, []);

    const scheduleNextRef = useRef<(delayMs: number) => void>(() => {});

    const runPoll = useCallback(() => {
        if (unmountedRef.current || !enabledRef.current) return;
        clearTimers();
        abortInFlight();

        if (typeof navigator !== 'undefined' && navigator.onLine === false) {
            const nextAttempt = attemptRef.current + 1;
            attemptRef.current = nextAttempt;
            const delayMs = Math.min(maxBackoffMs, baseBackoffMs * 2 ** Math.min(nextAttempt - 1, 6));
            retryAtRef.current = Date.now() + delayMs;
            setState('reconnecting');
            setAttempt(nextAttempt);
            setNextRetrySec(Math.ceil(delayMs / 1000));
            setLastError('Network offline');
            scheduleNextRef.current(delayMs);
            return;
        }

        const mySeq = ++seqRef.current;
        let outcome: 'pending' | 'ok' | 'failed' = 'pending';
        let failureReason = 'Connection interrupted';
        let finished = false;

        setState(attemptRef.current > 0 ? 'reconnecting' : 'syncing');

        const finalizeFailure = (reason: string) => {
            if (finished || unmountedRef.current || seqRef.current !== mySeq) return;
            finished = true;
            clearTimers();
            cancelRef.current = null;

            const nextAttempt = attemptRef.current + 1;
            attemptRef.current = nextAttempt;
            const delayMs = Math.min(maxBackoffMs, baseBackoffMs * 2 ** Math.min(nextAttempt - 1, 6));
            retryAtRef.current = Date.now() + delayMs;
            setState('reconnecting');
            setAttempt(nextAttempt);
            setNextRetrySec(Math.ceil(delayMs / 1000));
            setLastError(reason);
            scheduleNextRef.current(delayMs);
        };

        watchdogRef.current = setTimeout(() => {
            if (seqRef.current !== mySeq || finished) return;
            failureReason = `Request timed out after ${Math.round(requestTimeoutMs / 1000)}s`;
            outcome = 'failed';
            const token = cancelRef.current;
            cancelRef.current = null;
            if (token) {
                token.cancel();
            }
            finalizeFailure(failureReason);
        }, requestTimeoutMs);

        router.reload({
            only: onlyRef.current,
            showProgress: false,
            onCancelToken: (token) => {
                if (seqRef.current === mySeq && !finished) {
                    cancelRef.current = token;
                } else {
                    token.cancel();
                }
            },
            onSuccess: () => {
                if (seqRef.current !== mySeq || finished) return;
                outcome = 'ok';
            },
            onHttpException: (response) => {
                if (seqRef.current === mySeq && !finished) {
                    outcome = 'failed';
                    failureReason = `Server returned HTTP ${response.status}`;
                }
                return false;
            },
            onNetworkError: (error) => {
                if (seqRef.current === mySeq && !finished) {
                    outcome = 'failed';
                    failureReason = error?.message || 'Network error';
                }
                return false;
            },
            onError: () => {
                if (seqRef.current === mySeq && !finished) {
                    outcome = 'failed';
                    failureReason = 'Reload failed';
                }
            },
            onFinish: () => {
                if (finished || unmountedRef.current || seqRef.current !== mySeq) return;
                if (outcome === 'failed') {
                    finalizeFailure(failureReason);
                    return;
                }
                if (outcome === 'ok') {
                    finished = true;
                    clearTimers();
                    cancelRef.current = null;
                    attemptRef.current = 0;
                    retryAtRef.current = null;
                    setState(enabledRef.current ? 'live' : 'idle');
                    setAttempt(0);
                    setNextRetrySec(0);
                    setLastError(null);
                    setLastSyncedAt(new Date());
                    if (enabledRef.current) {
                        scheduleNextRef.current(intervalRef.current);
                    }
                    return;
                }
                // Cancelled manually or by unmount — clear timers without treating as failure.
                clearTimers();
                cancelRef.current = null;
            },
        });
    }, [abortInFlight, baseBackoffMs, clearTimers, maxBackoffMs, requestTimeoutMs]);

    scheduleNextRef.current = (delayMs: number) => {
        if (timerRef.current !== null) {
            clearTimeout(timerRef.current);
        }
        timerRef.current = setTimeout(() => {
            timerRef.current = null;
            runPoll();
        }, delayMs);
    };

    const reconnectNow = useCallback(() => {
        if (unmountedRef.current) return;
        const wasEnabled = enabledRef.current;
        enabledRef.current = true;
        attemptRef.current = 0;
        retryAtRef.current = null;
        setAttempt(0);
        setNextRetrySec(0);
        setLastError(null);
        runPoll();
        enabledRef.current = wasEnabled;
    }, [runPoll]);

    useEffect(() => {
        unmountedRef.current = false;
        if (!enabled) {
            seqRef.current += 1;
            clearTimers();
            abortInFlight();
            retryAtRef.current = null;
            setState('idle');
            setNextRetrySec(0);
            return;
        }

        attemptRef.current = 0;
        retryAtRef.current = null;
        setState('live');
        setAttempt(0);
        setNextRetrySec(0);
        setLastError(null);
        scheduleNextRef.current(intervalMs);

        const handleOnline = () => reconnectNow();
        const handleOffline = () => {
            seqRef.current += 1;
            clearTimers();
            abortInFlight();
            const nextAttempt = attemptRef.current + 1;
            attemptRef.current = nextAttempt;
            const delayMs = Math.min(maxBackoffMs, baseBackoffMs * 2 ** Math.min(nextAttempt - 1, 6));
            retryAtRef.current = Date.now() + delayMs;
            setState('reconnecting');
            setAttempt(nextAttempt);
            setNextRetrySec(Math.ceil(delayMs / 1000));
            setLastError('Network offline');
            scheduleNextRef.current(delayMs);
        };
        const handleVisibility = () => {
            if (document.visibilityState === 'visible' && enabledRef.current) {
                reconnectNow();
            }
        };

        window.addEventListener('online', handleOnline);
        window.addEventListener('offline', handleOffline);
        document.addEventListener('visibilitychange', handleVisibility);

        return () => {
            unmountedRef.current = true;
            seqRef.current += 1;
            clearTimers();
            abortInFlight();
            window.removeEventListener('online', handleOnline);
            window.removeEventListener('offline', handleOffline);
            document.removeEventListener('visibilitychange', handleVisibility);
        };
    }, [abortInFlight, baseBackoffMs, clearTimers, enabled, intervalMs, maxBackoffMs, reconnectNow]);

    useEffect(() => {
        if (state !== 'reconnecting') return;
        const ticker = setInterval(() => {
            if (retryAtRef.current === null) return;
            const secs = Math.max(0, Math.ceil((retryAtRef.current - Date.now()) / 1000));
            setNextRetrySec(secs);
        }, 1_000);
        return () => clearInterval(ticker);
    }, [state]);

    return {
        state,
        attempt,
        nextRetrySec,
        lastSyncedAt,
        lastError,
        reconnectNow,
    };
}
