import { createApp } from 'vue';
import { createPinia } from 'pinia';
import App from './App.vue';
import { installWalkBridge } from './compat/walkBridge';
// 旧页面的样式原样搬过来，三份按这个顺序接起来就是旧页面 <style> 里的全部内容（scripts/sync-styles.mjs）
import './styles/tokens.css';
import './styles/base.css';
import './styles/collab.css';
// 新页面自己的样式（数据管理页 ADR-109、项目管理页 ADR-108、增量任务页的「按名称」一档 ADR-098、规范规则监控页）：手写，不从旧分片生成，排在照搬的三份后面
import './styles/data.css';
import './styles/project.css';
import './styles/meta-rules.css';
import './styles/names.css';
// 侧栏站点树（跨服务器按工程归并、组网图标）：手写，同样排在照搬的分片后面
import './styles/fleet.css';
// 二进制 Hex 排查弹窗：手写，同样排在照搬的分片后面
import './styles/hex.css';
import './styles/rule-check.css';
import './styles/init-progress.css';
import './styles/verification.css';
import './styles/wizard.css';
import './styles/boot.css';
import './styles/history-archive.css';

const app = createApp(App);
app.use(createPinia());
// fleetStore 在这一步创建：地址栏里的 #token= 和 #import= 在第一个请求发出之前取走并擦掉
installWalkBridge();
// 直接挂在 body 上：旧样式把 body 当成纵向的弹性容器，顶栏、主体、页脚、各弹窗都是它的直接子元素，中间不能多一层
app.mount(document.body);
