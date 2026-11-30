export type StreamStatus = 'idle' | 'connecting' | 'connected' | 'closed' | 'error'

/** Keep a resting stream distinct from a real transport outage. */
export function streamStatusLabelKey(status: StreamStatus): string {
  switch (status) {
    case 'connected':
      return 'statusBar.operatorOnline'
    case 'connecting':
      return 'statusBar.operatorConnecting'
    case 'idle':
      return 'statusBar.operatorIdle'
    default:
      return 'statusBar.operatorOffline'
  }
}
