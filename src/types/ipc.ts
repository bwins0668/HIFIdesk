// Shared IPC contract — exact 1:1 mirror of `src-tauri/src/models.rs` (camelCase)

export interface IpcError {
  code:
    | "SiteAuthRequired"
    | "WrongArchivePassword"
    | "AudioEngineUnavailable"
    | "BaiduAuthRequired"
    | "DiskSpaceInsufficient"
    | "SecurityViolation"
    | "InvalidInput"
    | "NotFound"
    | "Network"
    | "Database"
    | "Io"
    | "Parse"
    | "Crypto"
    | "ExternalTool"
    | "Cancelled"
    | "LAN_PIN_REQUIRED"
    | "Internal";
  message: string;
}

export interface SiteAuthStatus {
  loggedIn: boolean;
  phoneMasked: string | null;
  checkedAt: number;
}

export type CatalogSection =
  | "Home"
  | "Hires"
  | "Class"
  | "Chanpai"
  | "FreeAudition"
  | "Latest"
  | "Search";

export interface FilterOption {
  label: string;
  paramName: string;
  paramValue: string;
  active: boolean;
}

export interface FilterGroup {
  title: string;
  options: FilterOption[];
}

export interface ArtistSummary {
  name: string;
  avatarUrl: string | null;
  albumCount: number | null;
  bio: string | null;
}

export interface AlbumCard {
  id: string;
  title: string;
  artist: string;
  coverUrl: string;
  formatBadge: string;
  isHires: boolean;
  isVipExclusive: boolean;
  isFree: boolean;
  updateDate: string | null;
  detailUrl: string;
}

export interface LatestDayGroup {
  date: string;
  summary: string;
  items: AlbumCard[];
}

export interface LabelCard {
  id: string;
  name: string;
  coverUrl: string;
  description: string;
  url: string;
}

export interface CatalogPage {
  section: CatalogSection;
  items: AlbumCard[];
  latestGroups: LatestDayGroup[];
  labels: LabelCard[];
  filterGroups: FilterGroup[];
  artistSummary: ArtistSummary | null;
  nextCursorUrl: string | null;
  fetchedAt: number;
  fromCache: boolean;
}

export interface AuditionTrack {
  title: string;
  artist: string;
  url: string;
  coverUrl: string | null;
  shareUrl?: string | null;
  sharePwd?: string | null;
  fsId?: number | null;
  isCloudStream?: boolean;
}

export interface BaiduShareFileEntry {
  fsId: number;
  filename: string;
  path: string;
  size: number;
  isDir: boolean;
  isAudio: boolean;
  isArchive: boolean;
  formatLabel: string;
}

export interface BaiduSharePreview {
  shareUrl: string;
  shareId: string;
  uk: string;
  files: BaiduShareFileEntry[];
  audioCount: number;
  archiveCount: number;
  totalBytes: number;
  hasDirectAudio: boolean;
}

export interface CloudStreamQueueItem {
  fsId: number;
  title: string;
  artist: string;
  size: number;
}

export interface CloudStreamPlayRequest {
  shareUrl: string;
  sharePwd?: string | null;
  fsId: number;
  title: string;
  artist: string;
  albumTitle: string;
  coverUrl?: string | null;
  queue?: CloudStreamQueueItem[] | null;
}

export interface DownloadLink {
  label: string;
  url: string;
  shareId: string | null;
  pwd: string | null;
}

export interface AlbumDetail {
  id: string;
  title: string;
  artist: string;
  coverUrl: string;
  formatSpec: string;
  priceText: string | null;
  specs: [string, string][];
  descriptionHtml: string;
  descriptionText: string;
  auditionTracks: AuditionTrack[];
  downloadLinks: DownloadLink[];
  unzipPassword: string | null;
  detailUrl: string;
  tracklist?: string[];
}

export interface BaiduConfig {
  appKey: string;
  hasSecretKey: boolean;
  appDirName: string;
}

export interface BaiduAuthStatus {
  configured: boolean;
  oauthConnected: boolean;
  webSessionReady: boolean;
  userName: string | null;
  vipType: number; // 0 = normal, 1 = VIP, 2 = SVIP
  totalBytes: number;
  usedBytes: number;
}

export interface BaiduOAuthStartResult {
  authUrl: string;
  redirectUri: string;
  mode: "loopback" | "oob";
}

export type TaskStage =
  | "Queued"
  | "Parsing"
  | "Transferring"
  | "FetchingLink"
  | "Downloading"
  | "Verifying"
  | "Extracting"
  | "Importing"
  | "Cleaning"
  | "Completed"
  | "Paused"
  | "NeedPassword"
  | "NeedBaiduLogin"
  | "Failed";

export interface DownloadTask {
  id: string;
  albumId: string;
  albumTitle: string;
  artist: string;
  coverUrl: string;
  formatBadge: string;
  shareUrl: string;
  sharePwd: string | null;
  unzipPassword: string | null;
  targetDir: string;
  outputDir: string | null;
  stage: TaskStage;
  progress: number;
  speedBytesPerSec: number;
  downloadedBytes: number;
  totalBytes: number;
  etaSeconds: number | null;
  message: string;
  errorDetail: string | null;
  cloudTempPath: string | null;
  localArchivePaths: string[];
  selectedFsIds?: number[] | null;
  selectedTrackNames?: string[] | null;
  syncToDap?: boolean;
  dapSynced?: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface EnqueueTaskRequest {
  albumId: string;
  albumTitle: string;
  artist: string;
  coverUrl: string;
  formatBadge: string;
  shareUrl: string;
  sharePwd: string | null;
  unzipPassword: string | null;
  targetDir: string | null;
  selectedFsIds?: number[] | null;
  selectedTrackNames?: string[] | null;
  syncToDap?: boolean;
}

export interface LocalAlbum {
  id: string;
  title: string;
  artist: string;
  formatBadge: string;
  sampleRate: number;
  bitDepth: number;
  coverPath: string | null;
  coverThumbPath?: string | null;
  coverUpdatedAt?: number;
  folderPath: string;
  trackCount: number;
  totalDurationSecs: number;
  isFavorite: boolean;
  addedAt: number;
  composer?: string;
  label?: string;
  catalogNo?: string;
  releaseYear?: number;
  officialDr?: number;
}

export interface LocalTrack {
  id: string;
  albumId: string;
  discNo: number;
  trackNo: number;
  title: string;
  artist: string;
  filePath: string;
  cuePath: string | null;
  startSecs: number;
  endSecs: number | null;
  durationSecs: number;
  format: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  bitrateKbps: number;
  isFavorite: boolean;
  coverPath?: string | null;
  coverThumbPath?: string | null;
  composer?: string;
}

export interface LibraryFolderNode {
  path: string;
  name: string;
  parentPath: string | null;
  isRoot: boolean;
  subfolderCount: number;
  directTrackCount: number;
  totalTrackCount: number;
  formatSummary: string;
  coverPath: string | null;
  coverThumbPath?: string | null;
}

export interface LibraryFolderBrowseResult {
  currentPath: string | null;
  parentPath: string | null;
  roots: string[];
  folders: LibraryFolderNode[];
  tracks: LocalTrack[];
}

export interface LibraryScanSummary {
  albumsCount: number;
  tracksCount: number;
  scannedDirs: number;
}

export interface LibraryPruneResult {
  removedAlbums: number;
  removedTracks: number;
}

export interface LyricLine {
  timeSecs: number;
  text: string;
}

export interface BookletImageItem {
  path: string;
  fileName: string;
  sizeBytes: number;
}

export interface BookletPdfItem {
  path: string;
  fileName: string;
  sizeBytes: number;
}

export interface RipLogItem {
  path: string;
  fileName: string;
  sizeBytes: number;
  encoding: string;
  toolHint: string;
  ripper?: string;
  summaryBadge: string;
  content: string;
}

export interface AlbumBookletAssets {
  bookletImages: BookletImageItem[];
  bookletPdfs: BookletPdfItem[];
}

export interface TrackMediaAssets {
  trackId: string;
  syncedLyrics: LyricLine[];
  plainLyrics: string | null;
  lyricSource: string | null;
  bookletImages: BookletImageItem[];
  bookletPdfs?: BookletPdfItem[];
  lyricOffsetMs?: number;
}

export interface M3uImportResult {
  playlistId: string;
  playlistName: string;
  matchedTracks: number;
  totalEntries: number;
}

export interface WaveformEnvelope {
  filePath: string;
  peaks: number[];
}

export interface UltrasonicSpectrumReport {
  binsDbfs: number[];
  maxFreqHz: number;
  nyquistHz: number;
  cutoffFreqHz: number | null;
  audibleBandMeanDbfs: number;
  ultrasonicBandMeanDbfs: number | null;
  verdict:
    | "nativeHiRes"
    | "suspectedUpsample"
    | "redBook44k"
    | "dsdNative1Bit"
    | "lossyTranscode"
    | string;
  verdictLabel: string;
}

export interface MasterPurityReport {
  filePath: string;
  format: string;
  containerBitDepth: number;
  effectiveBitDepth: number;
  purityVerdict:
    | "trueMaster"
    | "paddedContainer"
    | "dsd1Bit"
    | "standardLossless"
    | "lossy"
    | "corrupted"
    | string;
  purityLabel: string;
  sampleRate: number;
  channels: number;
  totalFrames: number;
  dynamicRangeDr: number | null;
  peakDbfs: number | null;
  rmsDbfs: number | null;
  clippedSamples: number;
  integrityOk: boolean;
  integrityDetail: string;
  spectrum?: UltrasonicSpectrumReport | null;
}

export interface DacCapabilities {
  deviceId: string;
  deviceName: string;
  exclusiveSupported: boolean;
  supportedSampleRates: number[];
  supportedBitDepths: number[];
  maxChannels: number;
  supportsMultichannel: boolean;
  dop64Supported: boolean;
  dop128Supported: boolean;
  probedAt: number;
}

export interface SacdIsoTrackInfo {
  trackNo: number;
  title: string;
  artist: string;
  startLsn: number;
  lengthLsn: number;
  durationSecs: number;
  isrc: string | null;
}

export interface SacdIsoInfo {
  isoPath: string;
  albumTitle: string;
  artist: string;
  catalogNumber: string;
  year: number | null;
  sampleRate: number;
  isDstCompressed: boolean;
  hasMultichannelArea: boolean;
  tracks: SacdIsoTrackInfo[];
}

export interface SacdExportProgressEvent {
  running: boolean;
  isoPath: string;
  currentTrack: string;
  tracksDone: number;
  tracksTotal: number;
  progress: number;
  cancelled: boolean;
  message: string;
}

export interface SacdExportResult {
  isoPath: string;
  outputDir: string;
  filesWritten: string[];
  tracksExported: number;
  bytesWritten: number;
  cancelled: boolean;
}

export interface CueSplitTrackItem {
  trackNo: number;
  title: string;
  artist: string;
  startSecs: number;
  endSecs: number;
  durationSecs: number;
  sectorAligned: boolean;
  outputFilename: string;
}

export interface CueSplitPreview {
  cuePath: string;
  audioPath: string;
  albumTitle: string;
  artist: string;
  sourceFormat: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  defaultOutputDir: string;
  tracks: CueSplitTrackItem[];
}

export interface CueSplitProgressEvent {
  running: boolean;
  cuePath: string;
  currentTrack: string;
  tracksDone: number;
  tracksTotal: number;
  progress: number;
  cancelled: boolean;
  message: string;
}

export interface CueSplitResult {
  cuePath: string;
  outputDir: string;
  filesWritten: string[];
  tracksSplit: number;
  bytesWritten: number;
  importedAlbumCount: number;
  cancelled: boolean;
}

export interface AbCompareSlot {
  track: LocalTrack;
  editionLabel: string;
  specBadge: string;
  ramReady: boolean;
}

export interface AbxTrialRecord {
  trialIndex: number;
  guessSlot: string;
  actualSlot: string;
  correct: boolean;
}

export interface AbCompareState {
  active: boolean;
  slotA: AbCompareSlot | null;
  slotB: AbCompareSlot | null;
  currentSlot: string;
  displayChannel: string;
  blindMode: boolean;
  blindRevealed: boolean;
  blindSwapped: boolean;
  abxActive: boolean;
  abxListeningTarget: string;
  abxTrialIndex: number;
  abxTargetTrials: number;
  abxCompletedTrials: number;
  abxCorrectCount: number;
  abxPValue: number | null;
  abxVerdictLabel: string;
  abxCompleted: boolean;
  abxHistory: AbxTrialRecord[];
}

export interface BatchEnqueueProgressEvent {
  running: boolean;
  done: number;
  total: number;
  enqueued: number;
  currentTitle: string;
  message: string;
}

export interface BatchEnqueueResult {
  requestedCount: number;
  enqueuedCount: number;
  skippedCount: number;
  failedAlbums: string[];
  taskIds: string[];
}

export interface AlbumPlayStat {
  albumId: string;
  playCount: number;
  lastPlayedAt: number;
}

export interface TrackPlayStat {
  trackId: string;
  albumId: string;
  playCount: number;
  lastPlayedAt: number;
}

export interface LibraryPlayHistorySnapshot {
  albumStats: AlbumPlayStat[];
  trackStats: TrackPlayStat[];
}

export interface BackupRestoreSummary {
  restoredFavorites: number;
  restoredPlaylists: number;
  restoredTracksLinked: number;
  settingsRestored: boolean;
}

export interface LibraryScanProgressEvent {
  running: boolean;
  stage: "discovering" | "indexing" | "completed" | string;
  dirsDone: number;
  dirsTotal: number;
  filesDone: number;
  filesTotal: number;
  albumsIndexed: number;
  tracksIndexed: number;
  progress: number;
  etaSeconds: number | null;
  currentDir: string;
}

export interface AppUpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  assetName: string | null;
  assetSize: number;
  downloadUrl: string | null;
  expectedSha256: string | null;
  releaseUrl: string;
  publishedAt: string | null;
}

export interface AppUpdateProgressEvent {
  stage:
    | "checking"
    | "upToDate"
    | "downloading"
    | "verifying"
    | "applying"
    | "restarting"
    | "failed"
    | string;
  progress: number;
  downloadedBytes: number;
  totalBytes: number;
  speedBytesPerSec: number;
  currentVersion: string;
  latestVersion: string | null;
  message: string;
}

export interface LibraryDeleteResult {
  deletedAlbumId: string | null;
  deletedTrackId: string | null;
  albumRemoved: boolean;
  filesDeleted: number;
  folderRemoved: boolean;
  sharedCuePreserved: boolean;
}

export interface Playlist {
  id: string;
  name: string;
  trackCount: number;
  createdAt: number;
}

export interface AudioDeviceInfo {
  id: string;
  name: string;
  isDefault: boolean;
  isUsbDac?: boolean;
}

export type AudioSignalQuality =
  | "bitPerfect"
  | "highQualityLossless"
  | "osMixerResampled"
  | "idle";

export interface AudioSignalPath {
  quality: AudioSignalQuality | string;
  summaryLabel: string;
  sourceCodec: string;
  sourceSampleRate: number;
  sourceBitDepth: number;
  sourceChannels: number;
  sourceBitrateKbps: number;
  decoderName: string;
  dspState: string;
  bitPerfectActive: boolean;
  exclusiveActive: boolean;
  outputDeviceId: string;
  outputDeviceName: string;
  outputSampleRate: number;
  outputFormat: string;
  outputChannels: number;
}

export interface PlaybackProgressEvent {
  positionSecs: number;
  durationSecs: number;
  bitrateKbps: number;
  isPlaying: boolean;
}

export type LoopMode = "list" | "one" | "shuffle";

export type GracefulStopMode =
  | "off"
  | "afterTrack"
  | "afterAlbum"
  | "timer15"
  | "timer30"
  | "timer60"
  | "timer90";

export interface PlaybackState {
  isPlaying: boolean;
  isAudition: boolean;
  currentTrack: LocalTrack | null;
  auditionTrack: AuditionTrack | null;
  positionSecs: number;
  durationSecs: number;
  volume: number;
  muted: boolean;
  loopMode: LoopMode;
  codecInfo: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  bitrateKbps?: number;
  wasapiExclusive: boolean;
  releaseExclusiveOnPause?: boolean;
  bitPerfectMode?: boolean;
  dsdOutputMode?: string;
  audioDevice: string;
  configuredDeviceName?: string;
  activeAudioDevice?: string;
  activeDeviceName?: string;
  deviceFallbackReason?: string | null;
  standbyDeviceName?: string | null;
  idleExclusiveReleased?: boolean;
  playbackError?: string | null;
  buffering?: boolean;
  bufferingText?: string | null;
  gracefulStopMode?: GracefulStopMode | string;
  gracefulStopTargetAt?: number | null;
  gracefulStopWaitTrackEnd?: boolean;
  ramPreloadActive?: boolean;
  ramPreloadBytes?: number;
  dopActive?: boolean;
  proAudioActive?: boolean;
  channelGuardEnabled?: boolean;
  channelGuardActive?: boolean;
  channelGuardNote?: string | null;
  signalPath?: AudioSignalPath;
  queue: LocalTrack[];
  queueIndex: number;
  queueRevision?: number;
  queueTotal?: number;
  queueOmitted?: boolean;
}

export interface AppSettings {
  defaultDownloadDir: string;
  folderTemplate: string;
  maxConcurrentDownloads: number;
  autoDeleteArchives: boolean;
  autoCleanCloudTemp: boolean;
  syncIntervalMinutes: number;
  wasapiExclusive: boolean;
  releaseExclusiveOnPause?: boolean;
  bitPerfectMode?: boolean;
  audioDeviceId: string;
  audioDeviceName?: string | null;
  autoSwitchUsbDac?: boolean;
  dacLockDelayMs?: number;
  dsdTargetSampleRate?: number;
  dsdOutputMode?: "pcm" | "native" | string;
  ramPreloadMaxMb?: number;
  antiPopDrainEnabled?: boolean;
  channelGuardEnabled?: boolean;
  mediaKeysEnabled?: boolean;
  closeToBackground?: boolean;
  extraLibraryDirs: string[];
  baiduAppDirName: string;
  preferredDapDeviceId?: string | null;
  dapTargetStorageId?: string | null;
  dapTargetRootDir?: string;
  dapCustomRoots?: string[];
  autoSyncDownloadsToDap?: boolean;
  autoFetchOnlineCovers?: boolean;
  autoMatchOnlineLyrics?: boolean;
  opticalRipTargetDir?: string | null;
  opticalAutoAction?: "notify" | "open" | "play" | string;
  pcLanShareEnabled?: boolean;
}

export interface OnlineCoverCandidate {
  id: string;
  source: string;
  title: string;
  artist: string;
  imageUrl: string;
  previewUrl: string;
  width: number;
  height: number;
  score: number;
}

export interface AlbumCoverUpdateResult {
  albumId: string;
  coverPath: string | null;
  coverThumbPath?: string | null;
  coverUpdatedAt: number;
  writtenToFolder: boolean;
  embeddedTracksUpdated: number;
}

export interface AutoFetchCoversSummary {
  checkedCount: number;
  updatedCount: number;
  skippedCount: number;
  failedCount: number;
}

export interface CoverAutoProgressEvent {
  running: boolean;
  done: number;
  total: number;
  updated: number;
  currentAlbumTitle: string;
}

export interface UpdateLocalAlbumMetaRequest {
  albumId: string;
  title: string;
  artist: string;
  renameFolder: boolean;
  newFolderName?: string | null;
  updateEmbeddedTags: boolean;
  composer?: string | null;
  label?: string | null;
  catalogNo?: string | null;
  releaseYear?: number | null;
}

export interface DapCacheStats {
  filesCount: number;
  totalBytes: number;
}

export interface NewReleaseNotice {
  latestDate: string;
  newCount: number;
  latestTitles: string[];
}

// ============================================================================
// Portable DAP / Player Integration Types
// ============================================================================

export type DapTransport = "wpdMtp" | "filesystem" | "lanWifi";

export interface LanDiscoveredDap {
  deviceId: string;
  deviceName: string;
  ip: string;
  httpPort: number;
  protocolVersion: number;
  paired: boolean;
  requiresPin: boolean;
}

export interface LanPairRequest {
  ip: string;
  port?: number | null;
  pin: string;
  deviceName?: string | null;
}

export interface PcLanServerStatus {
  enabled: boolean;
  running: boolean;
  localIp: string | null;
  httpPort: number;
  udpPort: number;
  pin: string;
  deviceName: string;
  deviceId: string;
  albumCount: number;
  trackCount: number;
  error: string | null;
}

export interface LanFavoritesSyncResult {
  deviceName: string;
  pushedCount: number;
  pulledCount: number;
  matchedLocalCount: number;
  totalRemoteCount: number;
  note: string;
}

export type DapStorageKind = "internal" | "sdCard" | "customFolder";

export interface DapStorageInfo {
  storageId: string;
  name: string;
  kind: DapStorageKind;
  fileSystem: string;
  totalBytes: number;
  freeBytes: number;
  usedBytes: number;
  readOnly: boolean;
}

export interface DapDeviceInfo {
  deviceId: string;
  name: string;
  model: string;
  manufacturer: string;
  transport: DapTransport;
  isFiioMatched: boolean;
  connected: boolean;
  rootPathHint: string | null;
  storages: DapStorageInfo[];
}

export interface DapAlbum {
  id: string;
  deviceId: string;
  storageId: string;
  storageName: string;
  storageKind: DapStorageKind;
  folderObjectId: string;
  parentObjectId: string;
  title: string;
  artist: string;
  folderName: string;
  relativePath: string;
  formatBadge: string;
  sampleRate: number;
  bitDepth: number;
  bitrateKbps?: number;
  trackCount: number;
  totalBytes: number;
  totalDurationSecs: number;
  coverPath?: string | null;
  coverThumbPath?: string | null;
  coverUpdatedAt?: number;
}

export interface DapTrack {
  id: string;
  deviceId: string;
  storageId: string;
  storageName: string;
  objectId: string;
  parentObjectId: string;
  albumId: string;
  albumTitle: string;
  title: string;
  artist: string;
  fileName: string;
  relativePath: string;
  discNo: number;
  trackNo: number;
  durationSecs: number;
  sizeBytes: number;
  format: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  bitrateKbps: number;
  modifiedAt: number;
  canDelete: boolean;
}

export interface DapFolderEntry {
  objectId: string;
  parentObjectId: string;
  storageId: string;
  name: string;
  relativePath: string;
  isDir: boolean;
  isAudio: boolean;
  sizeBytes: number;
  modifiedAt: number;
}

export interface DapUsbDiagnostic {
  kind: "spacedeskHijacked" | "usbDacMode" | "mtpLockedOrCharging" | string;
  title: string;
  detail: string;
  autoHealedSpacedesk: boolean;
}

export interface DapLibrarySnapshot {
  device: DapDeviceInfo | null;
  availableDevices: DapDeviceInfo[];
  albums: DapAlbum[];
  tracks: DapTrack[];
  totalAlbums: number;
  totalTracks: number;
  totalMusicBytes: number;
  scannedAt: number;
  scanning: boolean;
  enriching?: boolean;
  enrichDone?: number;
  enrichTotal?: number;
  hiddenJunkCount?: number;
  hiddenJunkBytes?: number;
  fromCache?: boolean;
  usbDiagnostic?: DapUsbDiagnostic | null;
}

export interface CachedDapTrackMeta {
  cacheKey: string;
  deviceId: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  durationSecs: number;
  bitrateKbps: number;
  coverPath: string | null;
}

export interface DapEnrichProgressEvent {
  deviceId: string;
  running: boolean;
  done: number;
  total: number;
  coversFound: number;
  specsProbed: number;
  currentItem: string;
}

export interface DapJunkCleanupResult {
  deletedCount: number;
  freedBytes: number;
  message: string;
  snapshot: DapLibrarySnapshot;
}

export interface DapJunkProgressEvent {
  running: boolean;
  deleted: number;
  total: number;
  failed: number;
  cancelled: boolean;
  message: string;
  deviceId?: string;
  done: number;
  deletedCount?: number;
  progress: number;
}

export interface DapCacheProgressEvent {
  running: boolean;
  trackId: string;
  title: string;
  bytesDone: number;
  totalBytes: number;
  progress: number;
  speedBytesPerSec: number;
}

export type DapDiffAlbumStatus = "missingOnDap" | "synced" | "partialOnDap" | string;

export interface DapDiffAlbumItem {
  localAlbumId: string;
  title: string;
  artist: string;
  formatBadge: string;
  trackCount: number;
  estimatedBytes: number;
  status: DapDiffAlbumStatus;
  dapTrackCount: number;
}

export interface DapDiffSummary {
  deviceId: string;
  deviceName: string;
  storageId: string;
  storageName: string;
  storageFreeBytes: number;
  missingAlbumsCount: number;
  syncedAlbumsCount: number;
  partialAlbumsCount: number;
  missingTotalBytes: number;
  items: DapDiffAlbumItem[];
}

export interface DapUpdateTrackRequest {
  deviceId: string;
  trackId: string;
  objectId: string;
  newFileName?: string | null;
  title?: string | null;
  artist?: string | null;
  album?: string | null;
  trackNo?: number | null;
  discNo?: number | null;
}

export interface DapUpdateAlbumRequest {
  deviceId: string;
  albumId: string;
  folderObjectId: string;
  newFolderName?: string | null;
  albumTitle?: string | null;
  artist?: string | null;
  updateEmbeddedTags: boolean;
}

export interface DapModifyResult {
  updatedCount: number;
  tagsWritten: boolean;
  renamed: boolean;
  message: string;
  snapshot: DapLibrarySnapshot;
}

export interface DapDeleteRequest {
  deviceId: string;
  objectIds: string[];
}

export interface DapDeleteResult {
  deletedCount: number;
  freedBytes: number;
  message: string;
  snapshot: DapLibrarySnapshot;
}

export interface DapSyncRequest {
  deviceId?: string | null;
  storageId?: string | null;
  targetRootDir?: string | null;
  localAlbumId?: string | null;
  localTrackIds?: string[] | null;
  downloadTaskId?: string | null;
  localPaths?: string[] | null;
  destSubfolderName?: string | null;
  overwriteExisting: boolean;
}

export interface DapSyncResult {
  jobId: string;
  deviceName: string;
  storageName: string;
  targetRelativePath: string;
  filesCopied: number;
  filesSkipped: number;
  bytesTransferred: number;
  snapshot: DapLibrarySnapshot;
}

export interface DapImportToLocalResult {
  destDir: string;
  filesImported: number;
  bytesCopied: number;
  librarySummary: LibraryScanSummary;
}

export interface DapStatusEvent {
  connected: boolean;
  scanning: boolean;
  autoDetected: boolean;
  device: DapDeviceInfo | null;
  availableDevices: DapDeviceInfo[];
  message: string;
  usbDiagnostic?: DapUsbDiagnostic | null;
}

export interface DapSyncProgressEvent {
  jobId: string;
  sourceKey: string;
  title: string;
  stage: string;
  currentFile: string;
  filesDone: number;
  filesTotal: number;
  bytesTransferred: number;
  bytesTotal: number;
  speedBytesPerSec: number;
  progress: number;
  message: string;
}

// ============================================================================
// v4.0 Batch Master & Ergonomics IPC Types
// ============================================================================

export interface BatchDeleteSummary {
  deletedAlbums: number;
  deletedTracks: number;
  filesDeleted: number;
  freedBytes: number;
  sharedCuePreserved: number;
  deletedAlbumIds: string[];
  deletedTrackIds: string[];
}

export interface BatchRenameRequest {
  albumIds: string[];
  overrideArtist?: string | null;
  folderTemplate?: string | null;
  renameFolders: boolean;
  updateEmbeddedTags: boolean;
}

export interface BatchRenamePreviewItem {
  albumId: string;
  currentTitle: string;
  currentArtist: string;
  nextArtist: string;
  currentFolder: string;
  nextFolder: string;
  willRenameFolder: boolean;
  conflict: string | null;
}

export interface BatchRenameResult {
  updatedAlbums: number;
  renamedFolders: number;
  updatedTagsCount: number;
  skippedConflicts: number;
  errors: string[];
}

export interface DuplicateEditionMember {
  album: LocalAlbum;
  qualityScore: number;
  totalBytes: number;
  recommendedKeep: boolean;
}

export interface DuplicateEditionGroup {
  groupKey: string;
  normalizedTitle: string;
  artist: string;
  editions: DuplicateEditionMember[];
}

export interface PlaylistBatchResult {
  playlistId: string | null;
  affectedCount: number;
  playlistsExported: number;
  outputFiles: string[];
}

export interface BatchPurityProgressEvent {
  running: boolean;
  done: number;
  total: number;
  anomaliesFound: number;
  currentTitle: string;
  progress: number;
  cancelled: boolean;
}

export interface BatchPurityItem {
  albumId: string;
  albumTitle: string;
  artist: string;
  trackId: string;
  trackTitle: string;
  filePath: string;
  format: string;
  sampleRate: number;
  containerBitDepth: number;
  effectiveBitDepth: number;
  dynamicRangeDr: number | null;
  clippedSamples: number;
  cutoffFreqHz: number | null;
  spectrumVerdict: string | null;
  purityVerdict: string;
  anomalyKind:
    | "clean"
    | "suspectedUpsample"
    | "paddedBitDepth"
    | "clipped"
    | "corrupted"
    | "lossy"
    | string;
  summaryLabel: string;
}

export interface BatchPurityReport {
  scannedTracks: number;
  cleanCount: number;
  upsampleCount: number;
  paddedCount: number;
  clippedCount: number;
  corruptedCount: number;
  cancelled: boolean;
  items: BatchPurityItem[];
}

export interface LibraryRootHealth {
  path: string;
  isDefault: boolean;
  online: boolean;
  albumCount: number;
  trackCount: number;
  totalBytes: number;
}

export interface PipelineBatchResult {
  affectedCount: number;
  failedCount: number;
  message: string;
}

export interface DapBatchProgressEvent {
  running: boolean;
  operation: "syncToDap" | "importToLocal" | "batchTag" | string;
  itemsDone: number;
  itemsTotal: number;
  bytesDone: number;
  bytesTotal: number;
  currentItem: string;
  progress: number;
  cancelled: boolean;
  message: string;
}

export interface DapBatchResult {
  operation: string;
  succeededCount: number;
  skippedCount: number;
  failedCount: number;
  bytesTransferred: number;
  cancelled: boolean;
  message: string;
  snapshot: DapLibrarySnapshot | null;
}

export interface DapBatchTagRequest {
  deviceId: string;
  albumIds: string[];
  artist?: string | null;
  updateEmbeddedTags: boolean;
}

// ============================================================================
// v5.0 Physical Optical Drive Transport & Idle-Release Types
// ============================================================================

export type OpticalMediaState =
  | "noDrive"
  | "empty"
  | "loading"
  | "audioCd"
  | "dataDisc"
  | "error";

export interface OpticalDriveInfo {
  driveLetter: string;
  friendlyName: string;
  vendor: string;
  product: string;
  revision: string;
  mediaPresent: boolean;
}

export interface OpticalTrack {
  id: string;
  discId: string;
  trackNo: number;
  discNo: number;
  title: string;
  artist: string;
  isrc: string | null;
  startLba: number;
  sectorCount: number;
  startSecs: number;
  endSecs: number | null;
  durationSecs: number;
  format: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  bitrateKbps: number;
  streamUrl: string;
  cuePath: string | null;
  ramCached: boolean;
}

export interface OpticalDiscSnapshot {
  state: OpticalMediaState;
  drives: OpticalDriveInfo[];
  activeDrive: string | null;
  discId: string | null;
  freedbId: string | null;
  discKind: "audioCd" | "enhancedCd" | "dataDisc" | string | null;
  albumTitle: string;
  artist: string;
  year: string | null;
  label: string | null;
  catalogNo: string | null;
  formatBadge: string;
  sampleRate: number;
  bitDepth: number;
  trackCount: number;
  totalDurationSecs: number;
  totalBytes: number;
  hasCdText: boolean;
  metadataSource: string;
  coverPath: string | null;
  coverUpdatedAt: number;
  coverLoading: boolean;
  bookletImages: string[];
  tracks: OpticalTrack[];
  ripping: boolean;
  errorMessage: string | null;
  updatedAt: number;
}

export interface OpticalUpdateMetaRequest {
  discId: string;
  albumTitle: string;
  artist: string;
  year?: string | null;
  label?: string | null;
  catalogNo?: string | null;
  trackTitles?: [number, string, string][] | null;
}

export interface OpticalRipRequest {
  driveLetter?: string | null;
  trackNumbers?: number[] | null;
  targetRootDir?: string | null;
  secureDoubleRead: boolean;
  syncToDap: boolean;
}

export interface OpticalRipProgressEvent {
  running: boolean;
  discId: string;
  currentTrackNo: number;
  currentTrackTitle: string;
  tracksDone: number;
  tracksTotal: number;
  progress: number;
  speedMultiplier: number;
  verifiedSectors: number;
  retriedSectors: number;
  cancelled: boolean;
  message: string;
}

export interface OpticalRipResult {
  discId: string;
  outputDir: string;
  tracksRipped: number;
  bytesWritten: number;
  retriedSectors: number;
  importedAlbumId: string | null;
  cancelled: boolean;
  message: string;
}

// ============================================================================
// v6.0 Full-Library Deduplication & High-Precision Cover Re-Match Types
// ============================================================================

export interface DedupScanProgressEvent {
  running: boolean;
  stage: string;
  done: number;
  total: number;
  groupsFound: number;
  recoverableBytes: number;
  progress: number;
  message: string;
}

export interface DedupTrackMember {
  track: LocalTrack;
  albumTitle: string;
  folderPath: string;
  sizeBytes: number;
  qualityScore: number;
  recommendedKeep: boolean;
  sharedBacking: boolean;
  hasCover: boolean;
}

export interface DedupTrackGroup {
  groupKey: string;
  displayTitle: string;
  displayArtist: string;
  matchKind: "exact" | "upgrade" | "similar";
  similarity: number;
  recoverableBytes: number;
  members: DedupTrackMember[];
}

export interface DedupAlbumMember {
  album: LocalAlbum;
  qualityScore: number;
  totalBytes: number;
  recommendedKeep: boolean;
}

export interface DedupAlbumGroup {
  groupKey: string;
  normalizedTitle: string;
  displayTitle: string;
  artist: string;
  matchKind: "exact" | "upgrade" | "similar";
  similarity: number;
  recoverableBytes: number;
  editions: DedupAlbumMember[];
}

export interface FullLibraryDedupReport {
  trackGroups: DedupTrackGroup[];
  albumGroups: DedupAlbumGroup[];
  scannedTracks: number;
  scannedAlbums: number;
  trackRecoverableBytes: number;
  albumRecoverableBytes: number;
  includeSimilar: boolean;
}

export interface DedupCleanupPair {
  deleteId: string;
  keepId?: string | null;
}

export interface DedupCleanupRequest {
  targetKind: "tracks" | "albums";
  items: DedupCleanupPair[];
  deleteFiles: boolean;
}

export interface DedupCleanupResult {
  deletedTracks: number;
  deletedAlbums: number;
  filesDeleted: number;
  freedBytes: number;
  migratedFavorites: number;
  migratedPlaylistEntries: number;
  sharedCuePreserved: number;
  deletedTrackIds: string[];
  deletedAlbumIds: string[];
}

export interface CoverRematchProgressEvent {
  running: boolean;
  done: number;
  total: number;
  updated: number;
  skipped: number;
  failed: number;
  currentAlbumId: string;
  currentAlbumTitle: string;
  currentArtist: string;
  matchedSource: string | null;
  matchedScore: number | null;
  matchedResolution: string | null;
  cancelled: boolean;
}

export interface BatchCoverRematchRequest {
  mode: "missing_only" | "selected" | "all_overwrite";
  albumIds?: string[] | null;
  embedToTracks: boolean;
  minScore?: number | null;
}

export interface BatchCoverRematchSummary {
  checkedCount: number;
  updatedCount: number;
  skippedCount: number;
  failedCount: number;
  cancelled: boolean;
}

// ============================================================================
// v6.1 Portable DAP Full-Device Deduplication & High-Precision Cover Re-Match
// ============================================================================

export interface DapDedupTrackMember {
  track: DapTrack;
  albumTitle: string;
  relativePath: string;
  storageName: string;
  sizeBytes: number;
  qualityScore: number;
  recommendedKeep: boolean;
  hasCover: boolean;
}

export interface DapDedupTrackGroup {
  groupKey: string;
  displayTitle: string;
  displayArtist: string;
  matchKind: 'exact' | 'upgrade' | 'similar';
  similarity: number;
  recoverableBytes: number;
  members: DapDedupTrackMember[];
}

export interface DapDedupAlbumMember {
  album: DapAlbum;
  qualityScore: number;
  totalBytes: number;
  recommendedKeep: boolean;
}

export interface DapDedupAlbumGroup {
  groupKey: string;
  normalizedTitle: string;
  displayTitle: string;
  artist: string;
  matchKind: 'exact' | 'upgrade' | 'similar';
  similarity: number;
  recoverableBytes: number;
  editions: DapDedupAlbumMember[];
}

export interface DapFullDedupReport {
  deviceId: string;
  deviceName: string;
  trackGroups: DapDedupTrackGroup[];
  albumGroups: DapDedupAlbumGroup[];
  scannedTracks: number;
  scannedAlbums: number;
  trackRecoverableBytes: number;
  albumRecoverableBytes: number;
  includeSimilar: boolean;
}

export interface DapDedupCleanupRequest {
  deviceId: string;
  targetKind: 'tracks' | 'albums';
  deleteIds: string[];
  keepIds: string[];
}

export interface DapDedupCleanupResult {
  deletedTracks: number;
  deletedAlbums: number;
  freedBytes: number;
  message: string;
  snapshot: DapLibrarySnapshot;
}

export interface DapBatchCoverRematchRequest {
  deviceId: string;
  mode: 'selected' | 'missing_only' | 'all_overwrite';
  albumIds?: string[] | null;
  writeToDeviceFolder?: boolean;
  embedToTracks?: boolean;
  minScore?: number | null;
}

// ============================================================================
// v10.0 Handoff, Album DR & Lossless Repackager Shared DTOs
// ============================================================================

export interface HandoffTrackDescriptor {
  id: string;
  title: string;
  artist: string;
  album: string;
  trackNo: number;
  discNo: number;
  relativePath: string;
  format: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  bitrateKbps: number;
  durationSecs: number;
  streamUrl: string;
}

export interface LanNowPlayingSnapshot {
  ok: boolean;
  isPlaying: boolean;
  positionSecs: number;
  loopMode: string;
  deviceName: string;
  currentTrack: HandoffTrackDescriptor | null;
  queue: HandoffTrackDescriptor[];
  queueIndex?: number;
  durationSecs?: number;
  outputDevice?: string;
  bitPerfect?: boolean;
  signalSummary?: string;
  coverUrl?: string | null;
  volumeScalar?: number | null;
  volumeLockedBitPerfect?: boolean;
}

export interface LanHandoffRequest {
  positionSecs?: number;
  autoPlay?: boolean;
  loopMode?: string;
  sourceBaseUrl?: string | null;
  sourcePin?: string | null;
  sourceDeviceName?: string | null;
  currentTrack?: HandoffTrackDescriptor | null;
  queue?: HandoffTrackDescriptor[];
}

export interface LanHandoffResult {
  ok: boolean;
  direction: string;
  trackTitle: string;
  positionSecs: number;
  matchedLocal: boolean;
  queueCount: number;
  deviceName: string;
}

export interface AlbumDrTrackEntry {
  trackId: string;
  discNo: number;
  trackNo: number;
  title: string;
  durationSecs: number;
  format: string;
  sampleRate: number;
  containerBitDepth: number;
  effectiveBitDepth: number;
  dynamicRangeDr: number | null;
  peakDbfs: number | null;
  rmsDbfs: number | null;
  clippedSamples: number;
}

export interface AlbumDrReport {
  albumId: string;
  albumTitle: string;
  artist: string;
  folderPath: string;
  formatSummary: string;
  trackCount: number;
  measuredTracks: number;
  officialDr: number | null;
  analyzedAt: string;
  tracks: AlbumDrTrackEntry[];
  reportText: string;
}

export interface RepackageTrackCandidate {
  trackId: string;
  discNo: number;
  trackNo: number;
  title: string;
  sourcePath: string;
  sourceFormat: string;
  targetFormat: string;
  mode: string;
  sampleRate: number;
  bitDepth: number;
  sizeBytes: number;
  eligible: boolean;
  skipReason: string | null;
}

export interface RepackagePreview {
  albumId: string;
  albumTitle: string;
  folderPath: string;
  availableModes: string[];
  defaultMode: string | null;
  tracks: RepackageTrackCandidate[];
}

export interface RepackageExecuteRequest {
  albumId: string;
  mode: string;
  trackIds?: string[] | null;
  replaceSource?: boolean;
}

export interface RepackageProgressEvent {
  running: boolean;
  albumId: string;
  mode: string;
  currentTrack: string;
  stage: string;
  tracksDone: number;
  tracksTotal: number;
  progress: number;
  cancelled: boolean;
  message: string;
}

export interface RepackageTrackOutcome {
  trackId: string;
  title: string;
  sourcePath: string;
  outputPath: string;
  hashAlgorithm: string;
  sourceHash: string;
  verifiedOutputHash: string;
  bytesBefore: number;
  bytesAfter: number;
  sourceReplaced: boolean;
}

export interface RepackageExecuteResult {
  albumId: string;
  mode: string;
  convertedCount: number;
  skippedCount: number;
  cancelled: boolean;
  bytesBefore: number;
  bytesAfter: number;
  outcomes: RepackageTrackOutcome[];
}

// ============================================================================
// v11.0 Shared DTOs (LAN Remote Transport, Tag/Filename Sync & Collection Journal)
// ============================================================================

export interface LanTransportCommand {
  action: string;
  positionSecs?: number | null;
  index?: number | null;
  loopMode?: string | null;
  albumId?: string | null;
  startIndex?: number | null;
}

export interface TagFilenamePreviewRequest {
  albumId: string;
  direction: string;
  template: string;
  onlyFillEmpty?: boolean;
}

export interface TagFilenameDiffItem {
  trackId: string;
  filePath: string;
  oldFileName: string;
  newFileName: string;
  oldDiscNo: number;
  newDiscNo: number;
  oldTrackNo: number;
  newTrackNo: number;
  oldTitle: string;
  newTitle: string;
  oldArtist: string;
  newArtist: string;
  changed: boolean;
  skipped: boolean;
  skipReason: string | null;
  conflictError: string | null;
}

export interface TagFilenamePreviewResult {
  albumId: string;
  albumTitle: string;
  direction: string;
  template: string;
  changeableCount: number;
  skippedCount: number;
  conflictCount: number;
  items: TagFilenameDiffItem[];
}

export interface TagFilenameApplyRequest {
  albumId: string;
  direction: string;
  template: string;
  onlyFillEmpty?: boolean;
  trackIds?: string[] | null;
}

export interface TagFilenameApplyResult {
  albumId: string;
  direction: string;
  updatedCount: number;
  skippedCount: number;
  preservedTrackIds: number;
}

export interface JournalAlbumEntry {
  albumLeaf: string;
  folderLeaf?: string;
  relativeHint: string;
  title: string;
  artist: string;
  officialDr?: number | null;
}

export interface JournalTrackEntry {
  albumLeaf: string;
  fileName: string;
  relativeHint: string;
  title: string;
  artist: string;
  album: string;
  discNo: number;
  trackNo: number;
}

export interface JournalPlaylistEntry {
  name: string;
  createdAt: number;
  tracks: JournalTrackEntry[];
}

export interface JournalAlbumPlayStat {
  album: JournalAlbumEntry;
  playCount: number;
  lastPlayedAt: number;
}

export interface JournalTrackPlayStat {
  track: JournalTrackEntry;
  playCount: number;
  lastPlayedAt: number;
}

export interface JournalLyricOffsetEntry {
  track: JournalTrackEntry;
  offsetMs: number;
  updatedAt: number;
}

export interface JournalAlbumDrEntry {
  album: JournalAlbumEntry;
  officialDr: number;
}

export interface JournalTrackBookmarkEntry {
  track: JournalTrackEntry;
  positionSecs: number;
  label: string;
  updatedAt: number;
}

export interface CollectionJournalBundle {
  formatVersion: number;
  exportedAt: number;
  deviceName: string;
  deviceId: string;
  favoriteAlbums: JournalAlbumEntry[];
  favoriteTracks: JournalTrackEntry[];
  playlists: JournalPlaylistEntry[];
  albumPlayStats: JournalAlbumPlayStat[];
  trackPlayStats: JournalTrackPlayStat[];
  lyricOffsets: JournalLyricOffsetEntry[];
  albumDrScores?: JournalAlbumDrEntry[];
  albumDrs?: JournalAlbumEntry[];
  trackBookmarks?: JournalTrackBookmarkEntry[];
}

export interface JournalMergeSummary {
  addedFavoriteAlbums: number;
  addedFavoriteTracks: number;
  mergedPlaylists: number;
  mergedPlaylistTracks: number;
  updatedAlbumPlayStats: number;
  updatedTrackPlayStats: number;
  updatedLyricOffsets: number;
  updatedAlbumDrScores?: number;
  mergedTrackBookmarks?: number;
}

export interface JournalSyncResult {
  deviceName: string;
  summary: JournalMergeSummary;
  remoteSummary: JournalMergeSummary | null;
  note: string;
}

export interface JournalExportResult {
  path: string;
  bytesWritten: number;
  favoriteAlbums: number;
  favoriteTracks: number;
  playlists: number;
  playStatEntries: number;
  lyricOffsets: number;
}

// ============================================================================
// v12.0 Shared DTOs (Integrity Verification, Stereo Telemetry, Smart Playlists,
// Remote Lyrics & Booklet Catalog)
// ============================================================================

export interface TrackIntegrityEntry {
  trackId: string;
  discNo: number;
  trackNo: number;
  title: string;
  format: string;
  status: string;
  statusLabel: string;
  embeddedMd5: string | null;
  computedMd5: string | null;
  crc32Hex: string;
  crc32SkipNullHex: string | null;
  logCrcHex: string | null;
  logCrcStatus: string;
  logCrcLabel: string;
  expectedFrames: number;
  decodedFrames: number;
  detail: string;
}

export interface AlbumIntegrityReport {
  albumId: string;
  albumTitle: string;
  folderPath: string;
  totalTracks: number;
  passedTracks: number;
  failedTracks: number;
  logMatchedTracks: number;
  logMismatchedTracks: number;
  ripLogFound: boolean;
  ripLogName: string | null;
  cancelled: boolean;
  analyzedAt: string;
  tracks: TrackIntegrityEntry[];
}

export interface IntegrityProgressEvent {
  running: boolean;
  albumId: string;
  currentTrack: string;
  tracksDone: number;
  tracksTotal: number;
  progress: number;
  cancelled: boolean;
  message: string;
}

export interface StereoTelemetrySnapshot {
  available: boolean;
  trackId: string;
  positionSecs: number;
  channels: number;
  isDsd: boolean;
  leftPeakDbfs: number;
  rightPeakDbfs: number;
  leftRmsDbfs: number;
  rightRmsDbfs: number;
  crestFactorDb: number;
  phaseCorrelation: number;
  clipping: boolean;
}

export interface SmartPlaylistRules {
  formats?: string[];
  minSampleRate?: number | null;
  minBitDepth?: number | null;
  minDr?: number | null;
  masterHiresOrDsd?: boolean;
  composerKeyword?: string | null;
  labelKeyword?: string | null;
  yearFrom?: number | null;
  yearTo?: number | null;
  favoritesOnly?: boolean;
  unplayedOnly?: boolean;
  unplayedOlderThanDays?: number | null;
  minPlayCount?: number | null;
  playedWithinDays?: number | null;
  limit?: number | null;
}

export interface SmartPlaylistRecord {
  id: string;
  name: string;
  rules: SmartPlaylistRules;
  sortOrder: string;
  isBuiltin: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface SmartPlaylistUpsertRequest {
  id?: string | null;
  name: string;
  rules: SmartPlaylistRules;
  sortOrder?: string | null;
}

export interface SmartPlaylistEvaluation {
  playlist: SmartPlaylistRecord;
  albumCount: number;
  trackCount: number;
  totalDurationSecs: number;
  albums: LocalAlbum[];
  tracks: LocalTrack[];
}

export interface RemoteLyricsResponse {
  ok: boolean;
  trackId: string;
  hasLyrics: boolean;
  lyricSource: string | null;
  lyricOffsetMs: number;
  syncedLyrics: LyricLine[];
  plainLyrics: string | null;
}

export interface RemoteBookletFileItem {
  index: number;
  kind: string;
  fileName: string;
  sizeBytes: number;
  mimeType: string;
  url: string;
}

export interface RemoteBookletCatalog {
  ok: boolean;
  albumId: string;
  albumTitle: string;
  files: RemoteBookletFileItem[];
  booklets?: RemoteBookletFileItem[];
  ripLogs: RipLogItem[];
}

// ============================================================================
// v13.0 Shared DTOs (Edition Diff Laboratory, Track Bookmarks & A-B Loop)
// ============================================================================

export interface EditionDiffRequest {
  trackAId?: string | null;
  fileAPath?: string | null;
  labelA?: string | null;
  trackBId?: string | null;
  fileBPath?: string | null;
  labelB?: string | null;
}

export interface EditionTrackMetrics {
  trackId: string | null;
  title: string;
  artist: string;
  albumTitle: string;
  editionLabel: string;
  filePath: string;
  format: string;
  sampleRate: number;
  channels: number;
  durationSecs: number;
  containerBitDepth: number;
  effectiveBitDepth: number;
  isBitPadded: boolean;
  isDsd: boolean;
  purityVerdict: string;
  purityLabel: string;
  dynamicRangeDr: number | null;
  peakDbfs: number | null;
  rmsDbfs: number | null;
  crestFactorDb: number | null;
  clippedSamples: number;
  spectrumBinsDbfs: number[];
  alignedBinsDbfs: number[];
  validBinCount: number;
  nyquistHz: number;
  cutoffFreqHz: number | null;
  audibleBandMeanDbfs: number;
  ultrasonicBandMeanDbfs: number | null;
  spectrumVerdict: string;
  spectrumVerdictLabel: string;
}

export interface EditionDiffReport {
  trackA: EditionTrackMetrics;
  trackB: EditionTrackMetrics;
  sharedMaxFreqHz: number;
  drDelta: number | null;
  rmsDeltaDb: number | null;
  peakDeltaDb: number | null;
  ultrasonicDeltaDb: number | null;
  clippedDelta: number;
  loudnessWarWarning: boolean;
  fakeHiresWarning: boolean;
  summaryVerdict: string;
}

export interface TrackBookmark {
  id: string;
  trackId: string;
  positionSecs: number;
  label: string;
  createdAt: number;
  updatedAt: number;
}

export interface TrackBookmarkUpsertRequest {
  id?: string | null;
  trackId: string;
  positionSecs: number;
  label?: string | null;
}

export interface AbPassageLoopState {
  mode: 'off' | 'pointA' | 'looping';
  trackId: string | null;
  pointASecs: number | null;
  pointBSecs: number | null;
}

// Tauri Event Names & Payloads
export const TAURI_EVENTS = {
  PIPELINE_UPDATED: "pipeline:updated",
  PLAYER_STATE: "player:state",
  PLAYER_PROGRESS: "player:progress",
  PLAYER_ERROR: "player:error",
  SITE_NEW_RELEASES: "site:new-releases",
  BAIDU_OAUTH_UPDATED: "baidu:oauth-updated",
  LIBRARY_COVER_UPDATED: "library:cover-updated",
  LIBRARY_COVER_PROGRESS: "library:cover-progress",
  LIBRARY_COVER_REMATCH_PROGRESS: "library:cover-rematch-progress",
  LIBRARY_DEDUP_PROGRESS: "library:dedup-progress",
  LIBRARY_SCAN_PROGRESS: "library:scan-progress",
  LIBRARY_AUTO_REFRESHED: "library:auto-refreshed",
  LIBRARY_BATCH_PURITY_PROGRESS: "library:batch-purity-progress",
  LIBRARY_REPACKAGE_PROGRESS: "library:repackage-progress",
  LIBRARY_INTEGRITY_PROGRESS: "library:integrity-progress",
  UPDATER_PROGRESS: "updater:progress",
  DAP_STATUS_CHANGED: "dap:status-changed",
  DAP_LIBRARY_UPDATED: "dap:library-updated",
  DAP_ENRICH_PROGRESS: "dap:enrich-progress",
  DAP_SYNC_PROGRESS: "dap:sync-progress",
  DAP_JUNK_PROGRESS: "dap:junk-progress",
  DAP_CACHE_PROGRESS: "dap:cache-progress",
  DAP_BATCH_PROGRESS: "dap:batch-progress",
  SACD_EXPORT_PROGRESS: "sacd:export-progress",
  CUE_SPLIT_PROGRESS: "cue:split-progress",
  CATALOG_BATCH_PROGRESS: "catalog:batch-progress",
  OPTICAL_STATUS_CHANGED: "optical:status-changed",
  OPTICAL_RIP_PROGRESS: "optical:rip-progress",
} as const;

export interface PipelineUpdatedEvent {
  task: DownloadTask;
  tasks?: DownloadTask[] | null;
}

export type PlayerStateEvent = PlaybackState;
export type SiteNewReleasesEvent = NewReleaseNotice;
