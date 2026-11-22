// SAI 的“备份”页（底栏切过去）：列表上浮着搜索卡片和 FAB（筛选器）。性质同 scroll-down-up：滚回顶后画面与初始一致。
import base from './scroll-down-up.mjs'
export default { name: 'sai-backup-scroll', needs: 'list', pkgs: ['com.aefyr.sai'],
  steps: [['open'], ['waitStable'], ['tap', { desc: '备份' }], ['waitStable'], ['mark', 'top'], ['scrollBy', 2400], ['mark', 'down'], ['scrollBy', -2400], ['scrollEdge', -1], ['mark', 'up'], ['waitStable']],
  check: base.check }
