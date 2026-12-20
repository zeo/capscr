// Work already requested by the user still finishes. Its UI result only
// belongs to the capture that started it, even if a replacement has the
// same path on disk.
export async function runForEditorSession<T>(
  currentSession: () => number,
  work: () => Promise<T>,
  onSuccess: (value: T) => void,
  onFailure: (error: unknown) => void,
): Promise<void> {
  const started = currentSession();
  try {
    const value = await work();
    if (currentSession() === started) onSuccess(value);
  } catch (error) {
    if (currentSession() === started) onFailure(error);
  }
}
