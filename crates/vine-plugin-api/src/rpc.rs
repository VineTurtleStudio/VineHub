//! RPC 协议 v1：JSON-RPC 2.0 风格，一行一条 UTF-8 JSON。
//!
//! - 请求带 `id`，响应必须回相同 `id`（配对 = 终态）
//! - 通知（如 `task.progress`、`task.cancel`）不带 `id`
//! - stderr 一律视为日志，不参与协议

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::codes;

/// 规范 v1 中的固定方法名。
pub mod method {
    /// 连接后宿主必发握手。
    pub const PLUGIN_INFO: &str = "plugin.info";
    /// 心跳（宿主每 15s）。
    pub const PING: &str = "ping";
    /// vinePulse 扫描启动。
    pub const SCAN_START: &str = "scan.start";
    /// vineFerry 转移启动（复制/移动 + 哈希校验）。
    pub const TRANSFER_START: &str = "transfer.start";
    /// vineFerry 按清单事后校验启动。
    pub const VERIFY_START: &str = "verify.start";
    /// vinePress 试算分类（不落盘）。
    pub const PLAN_START: &str = "plan.start";
    /// vinePress 查找重复文件。
    pub const DUPES_FIND: &str = "dupes.find";
    /// vinePress 执行导出（试算结果 → 压缩包）。
    pub const EXPORT_START: &str = "export.start";
    /// vineSync 试算同步差异（不落盘）。
    pub const SYNC_PREVIEW: &str = "sync.preview";
    /// vineSync 执行同步。
    pub const SYNC_START: &str = "sync.start";
    /// vineSync 列出已注册本地卷。
    pub const VOLUME_LIST: &str = "volume.list";
    /// vineSync 探测本地卷（只读，不落库）。
    pub const VOLUME_PROBE: &str = "volume.probe";
    /// vineSync 注册本地卷为在用。
    pub const VOLUME_REGISTER: &str = "volume.register";
    /// vineSync 注销本地卷。
    pub const VOLUME_UNREGISTER: &str = "volume.unregister";
    /// vineSync 库模式状态（卷/根/节点/待物化操作）。
    pub const VAULT_STATUS: &str = "vault.status";
    /// vineSync 从本地目录扫描建库（只读源目录）。
    pub const VAULT_IMPORT: &str = "vault.import";
    /// vineSync 列出库节点（按父节点分页）。
    pub const VAULT_LIST: &str = "vault.list";
    /// vineSync 清空逻辑库（不删磁盘文件）。
    pub const VAULT_CLEAR: &str = "vault.clear";
    /// vineSync 逻辑改名（只改库，不落盘）。
    pub const VAULT_RENAME: &str = "vault.rename";
    /// vineSync 逻辑移动（只改库，不落盘）。
    pub const VAULT_MOVE: &str = "vault.move";
    /// vineSync 逻辑复制（只改库，不落盘）。
    pub const VAULT_COPY: &str = "vault.copy";
    /// vineSync 逻辑删除（软删，不落盘）。
    pub const VAULT_DELETE: &str = "vault.delete";
    /// vineSync 撤销最后一条未物化的操作。
    pub const VAULT_UNDO: &str = "vault.undo";
    /// vineSync 操作历史。
    pub const VAULT_OPS: &str = "vault.ops";
    /// vineSync 预览物化计划（不落盘）。
    pub const MATERIALIZE_PREVIEW: &str = "materialize.preview";
    /// vineSync 执行物化（落盘）。
    pub const MATERIALIZE_START: &str = "materialize.start";
    /// vineSync 取消运行中的物化任务。
    pub const MATERIALIZE_CANCEL: &str = "materialize.cancel";
    /// vineSync 预览扫描对账差异（task 式，只读磁盘）。
    pub const VAULT_RECONCILE: &str = "vault.reconcile";
    /// vineSync 应用对账差异（只写逻辑库，不写用户文件）。
    pub const VAULT_RECONCILE_APPLY: &str = "vault.reconcile.apply";
    /// vineSync 回收站列表。
    pub const VAULT_RECYCLE_LIST: &str = "vault.recycle.list";
    /// vineSync 从回收站还原。
    pub const VAULT_RECYCLE_RESTORE: &str = "vault.recycle.restore";
    /// vineSync 彻底删除索引行（不碰磁盘）。
    pub const VAULT_RECYCLE_PURGE: &str = "vault.recycle.purge";
    /// vineSync 回收站自动过期（只清索引，不碰磁盘）。
    pub const VAULT_RECYCLE_EXPIRE: &str = "vault.recycle.expire";
    /// vineSync 搜索逻辑库。
    pub const VAULT_SEARCH: &str = "vault.search";
    /// vineSync 批量逻辑操作。
    pub const VAULT_BATCH: &str = "vault.batch";
    /// vineSync 容量面板。
    pub const VAULT_CAPACITY: &str = "vault.capacity";
    /// vineSync 配置/清除库根的镜像落点。
    pub const VAULT_SET_MIRROR: &str = "vault.setMirror";
    /// vineSync 镜像全量初始化（task 式，只写镜像目录）。
    pub const VAULT_SEED_MIRROR: &str = "vault.seedMirror";
    /// vineCurator 建库根目录（headless 注册）。
    pub const LIBRARY_ADD_ROOT: &str = "library.addRoot";
    /// vineCurator 列出已注册根目录。
    pub const LIBRARY_ROOTS: &str = "library.roots";
    /// vineCurator 扫描根目录入库。
    pub const LIBRARY_SCAN: &str = "library.scan";
    /// vineCurator 全文检索。
    pub const SEARCH_ITEMS: &str = "search.items";
    /// VinePalmaCursor 格式转换（图片/cur/ani → cur 或 ani）。
    pub const FILE_CONVERT: &str = "file.convert";
    // ---- P3.3 vinePress GUI 面覆盖 ----
    /// 探测外部工具（rar/7z）。
    pub const TOOLS_PROBE: &str = "tools.probe";
    /// 全保真目录扫描（返回 ScanResponse：树 + entries）。
    pub const SCAN_DIRECTORY: &str = "scan.directory";
    /// 保存项目文件。
    pub const PROJECT_SAVE: &str = "project.save";
    /// 加载项目文件。
    pub const PROJECT_LOAD: &str = "project.load";
    /// 列目录。
    pub const FS_LIST: &str = "fs.list";
    /// 建目录。
    pub const FS_MKDIR: &str = "fs.mkdir";
    /// 命名方案列表。
    pub const NAMES_PROFILES: &str = "names.profiles";
    /// 预览备注文本。
    pub const NOTES_PREVIEW: &str = "notes.preview";
    // ---- P3.3 vineSync GUI 面覆盖 ----
    /// 读取状态（config + 空 pair 状态；headless 无在线同步器）。
    pub const STATE_GET: &str = "state.get";
    /// 校验并保存 config.json。
    pub const CONFIG_SAVE: &str = "config.save";
    /// 历史日志列表。
    pub const HISTORY_LIST: &str = "history.list";
    /// 清空历史日志。
    pub const HISTORY_CLEAR: &str = "history.clear";
    /// 导出历史日志 CSV。
    pub const HISTORY_EXPORT: &str = "history.export";
    /// 测试路径在包含/排除规则下是否参与同步。
    pub const FILTER_TEST: &str = "filter.test";
    /// 清理超期版本副本。
    pub const VERSIONS_CLEANUP: &str = "versions.cleanup";
    /// 列出文件夹对的版本备份文件。
    pub const VERSIONS_LIST: &str = "versions.list";
    /// 把版本备份还原到原始路径（可选同时还原到源）。
    pub const VERSIONS_RESTORE: &str = "versions.restore";
    /// 应用信息（便携模式/数据目录/版本）。
    pub const APP_INFO: &str = "app.info";
    // ---- P3.3 vineCurator GUI 面覆盖 ----
    /// 数据库信息（catalog.sqlite 路径）。
    pub const DB_INFO: &str = "db.info";
    /// 读取设置键值。
    pub const SETTINGS_GET: &str = "settings.get";
    /// 保存设置键值。
    pub const SETTINGS_SAVE: &str = "settings.save";
    /// 移除根目录（只删索引）。
    pub const ROOTS_REMOVE: &str = "roots.remove";
    /// 重定向根目录（盘符漂移）。
    pub const ROOTS_REDIRECT: &str = "roots.redirect";
    /// 分页列条目。
    pub const ITEMS_LIST: &str = "items.list";
    /// 总览计数（by_type/by_status）。
    pub const OVERVIEW_GET: &str = "overview.get";
    /// 条目详情。
    pub const ITEM_GET: &str = "item.get";
    /// 批量设置条目字段（status/rating 等）。
    pub const ITEM_SET_FIELDS: &str = "item.setFields";
    /// 打开路径（shell）。
    pub const PATH_OPEN: &str = "path.open";
    /// 定位路径（explorer /select）。
    pub const PATH_REVEAL: &str = "path.reveal";
    /// 分类树列表。
    pub const CATEGORIES_LIST: &str = "categories.list";
    /// 创建分类。
    pub const CATEGORY_CREATE: &str = "category.create";
    /// 重命名分类。
    pub const CATEGORY_RENAME: &str = "category.rename";
    /// 移动分类。
    pub const CATEGORY_MOVE: &str = "category.move";
    /// 删除分类。
    pub const CATEGORY_DELETE: &str = "category.delete";
    /// 整体替换条目分类归属。
    pub const ITEM_CATEGORIES_SET: &str = "item.categories.set";
    /// 批量增量归类。
    pub const ITEM_CATEGORIES_ADD: &str = "item.categories.add";
    /// 标签词表。
    pub const TAGS_LIST: &str = "tags.list";
    /// 创建标签。
    pub const TAG_CREATE: &str = "tag.create";
    /// 重命名标签。
    pub const TAG_RENAME: &str = "tag.rename";
    /// 添加标签别名。
    pub const TAG_ALIAS_ADD: &str = "tag.alias.add";
    /// 合并标签。
    pub const TAGS_MERGE: &str = "tags.merge";
    /// 批量打标。
    pub const ITEM_TAGS_SET: &str = "item.tags.set";
    /// 批量去标。
    pub const ITEM_TAGS_REMOVE: &str = "item.tags.remove";
    /// 智能集合列表。
    pub const COLLECTIONS_LIST: &str = "collections.list";
    /// 保存智能集合。
    pub const COLLECTION_SAVE: &str = "collection.save";
    /// 预览智能集合。
    pub const COLLECTION_PREVIEW: &str = "collection.preview";
    /// 规则列表。
    pub const RULES_LIST: &str = "rules.list";
    /// 保存规则。
    pub const RULE_SAVE: &str = "rule.save";
    /// 删除规则。
    pub const RULE_DELETE: &str = "rule.delete";
    /// 后台哈希任务。
    pub const HASH_START: &str = "hash.start";
    /// 后台元数据任务。
    pub const META_START: &str = "meta.start";
    /// 后台规则任务。
    pub const RULE_START: &str = "rule.start";
    /// 后台自动分类任务。
    pub const AUTOCAT_START: &str = "autocat.start";
    /// 后台重复检测任务。
    pub const DUPE_START: &str = "dupe.start";
    /// 后台 OCR 任务。
    pub const OCR_START: &str = "ocr.start";
    /// 重复报告（只读）。
    pub const DUPES_LIST: &str = "dupes.list";
    /// OCR 待识别数。
    pub const OCR_PENDING: &str = "ocr.pending";
    /// 生成/复用缩略图。
    pub const THUMB_ENSURE: &str = "thumb.ensure";
    /// 立即备份。
    pub const BACKUP_NOW: &str = "backup.now";
    /// 导出标签/分类 JSON。
    pub const PORT_EXPORT: &str = "port.export";
    /// 导入标签/分类 JSON。
    pub const PORT_IMPORT: &str = "port.import";
    /// 初始管理员（仅 users 空）。
    pub const ADMIN_SETUP: &str = "admin.setup";
    /// 当前会话用户。
    pub const SESSION_GET: &str = "session.get";
    /// 登录。
    pub const AUTH_LOGIN: &str = "auth.login";
    /// 退出。
    pub const AUTH_LOGOUT: &str = "auth.logout";
    /// 修改密码。
    pub const AUTH_PASSWORD_CHANGE: &str = "auth.password.change";
    /// 用户列表。
    pub const USERS_LIST: &str = "users.list";
    /// 创建用户。
    pub const USER_CREATE: &str = "user.create";
    /// 删除用户。
    pub const USER_DELETE: &str = "user.delete";
    /// 设置用户角色。
    pub const USER_ROLE_SET: &str = "user.role.set";
    /// 审计日志。
    pub const AUDIT_LIST: &str = "audit.list";
    // ---- P3.3 VinePalmaCursor GUI 面覆盖 ----
    /// 由像素载荷构建 .cur 并写入指定路径。
    pub const EXPORT_CUR_TO_PATH: &str = "file.exportCur";
    /// 由帧载荷构建 .ani 并写入指定路径。
    pub const EXPORT_ANI_TO_PATH: &str = "file.exportAni";
    /// 从路径读取并自动检测格式导入。
    pub const IMPORT_FROM_PATH: &str = "file.importPath";
    /// 取消任务（通知）。
    pub const TASK_CANCEL: &str = "task.cancel";
    /// 进度通知。
    pub const TASK_PROGRESS: &str = "task.progress";
}

/// 请求 id：数字或字符串。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    String(String),
}

impl From<i64> for RequestId {
    fn from(v: i64) -> Self {
        Self::Number(v)
    }
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::String(s) => write!(f, "{s}"),
        }
    }
}

/// 请求消息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl RpcRequest {
    /// 构造请求。
    pub fn new(id: impl Into<Option<RequestId>>, method: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id: id.into(),
            method: method.into(),
            params: None,
        }
    }

    /// 附带参数。
    pub fn with_params(mut self, params: impl Serialize) -> Result<Self, RpcMessageError> {
        self.params = Some(serde_json::to_value(params).map_err(|e| RpcMessageError {
            code: codes::INVALID_PARAMS,
            message: e.to_string(),
        })?);
        Ok(self)
    }

    /// 通知（无 id）。
    pub fn notification(method: impl Into<String>) -> Self {
        Self::new(None, method)
    }

    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

/// 错误对象。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// 响应消息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    /// 成功响应（必带 id 配对）。
    pub fn success(id: RequestId, result: impl Serialize) -> Result<Self, RpcMessageError> {
        let result = serde_json::to_value(result).map_err(|e| RpcMessageError {
            code: codes::PLUGIN_INTERNAL,
            message: e.to_string(),
        })?;
        Ok(Self {
            jsonrpc: "2.0".into(),
            id: Some(id),
            result: Some(result),
            error: None,
        })
    }

    /// 错误响应。
    pub fn error(id: Option<RequestId>, error: RpcError) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(error),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.error.is_none()
    }
}

/// 行解码 / 编码错误（可映射为错误码响应）。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("[{code}] {message}")]
pub struct RpcMessageError {
    pub code: i32,
    pub message: String,
}

impl RpcMessageError {
    pub fn parse(message: impl Into<String>) -> Self {
        Self {
            code: codes::PARSE_ERROR,
            message: message.into(),
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self {
            code: codes::INVALID_REQUEST,
            message: message.into(),
        }
    }

    /// 转为协议错误对象。
    pub fn into_rpc_error(self) -> RpcError {
        RpcError::new(self.code, self.message)
    }
}

/// 序列化为单行 JSON（禁止内嵌换行）。
pub fn to_line<T: Serialize>(value: &T) -> Result<String, RpcMessageError> {
    let line = serde_json::to_string(value).map_err(|e| RpcMessageError {
        code: codes::PLUGIN_INTERNAL,
        message: e.to_string(),
    })?;
    if line.contains('\n') || line.contains('\r') {
        return Err(RpcMessageError::invalid_request(
            "编码结果包含换行，违反行分隔协议",
        ));
    }
    Ok(line)
}

/// 解析一行输入为请求。
pub fn parse_request_line(line: &str) -> Result<RpcRequest, RpcMessageError> {
    let value: Value = serde_json::from_str(line).map_err(|e| RpcMessageError::parse(e.to_string()))?;
    let req: RpcRequest =
        serde_json::from_value(value).map_err(|e| RpcMessageError::invalid_request(e.to_string()))?;
    if req.jsonrpc != "2.0" {
        return Err(RpcMessageError::invalid_request(format!(
            "jsonrpc 版本必须为 \"2.0\"，得到 {:?}",
            req.jsonrpc
        )));
    }
    if req.method.trim().is_empty() {
        return Err(RpcMessageError::invalid_request("method 不能为空"));
    }
    Ok(req)
}

/// 解析一行输入为响应。
pub fn parse_response_line(line: &str) -> Result<RpcResponse, RpcMessageError> {
    let value: Value = serde_json::from_str(line).map_err(|e| RpcMessageError::parse(e.to_string()))?;
    let resp: RpcResponse =
        serde_json::from_value(value).map_err(|e| RpcMessageError::invalid_request(e.to_string()))?;
    if resp.jsonrpc != "2.0" {
        return Err(RpcMessageError::invalid_request(format!(
            "jsonrpc 版本必须为 \"2.0\"，得到 {:?}",
            resp.jsonrpc
        )));
    }
    if resp.result.is_some() && resp.error.is_some() {
        return Err(RpcMessageError::invalid_request(
            "result 与 error 不得同时出现",
        ));
    }
    // 纯通知行（无 id 且无 result/error）不是响应
    if resp.id.is_none() && resp.result.is_none() && resp.error.is_none() {
        return Err(RpcMessageError::invalid_request(
            "缺少 id 与 result/error，不是响应消息",
        ));
    }
    Ok(resp)
}

// ---------- 规范 v1 载荷 DTO ----------

/// `plugin.info` 的 result 载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub id: String,
    pub version: String,
    pub api_version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// `scan.start` 参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanStartParams {
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// 强制深度解码（超过大小阈值也解码）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep: Option<bool>,
    /// 全面检测模式：取消全部大小限制，深度解码与内容级强化检查全开（慢但最彻底）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<bool>,
    /// 哈希清单模式（`.sha256` / `.md5` / `.sfv`）：以清单中的文件为扫描目标并比对
    /// 哈希；提供时忽略 path 与 types（对齐 CLI `-m`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
}

/// `scan.start` 的即时 result（终态响应另带 ok/bad/report）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStartResult {
    pub task_id: String,
}

/// `transfer.start` 参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferStartParams {
    /// 源文件/目录（可多项）。
    pub sources: Vec<String>,
    /// 目标目录。
    pub dest: String,
    /// "copy" 或 "move"（默认 copy）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// 哈希算法："sha256" | "xxh3" | "crc32" | "md5"（默认 sha256）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algo: Option<String>,
    /// 冲突策略："skip" | "overwrite" | "rename"（默认 rename）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    /// 完美校验：写后额外复读源文件比对（默认 false）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perfect: Option<bool>,
    /// 跳过同 size+mtime 的文件（默认 true）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_identical: Option<bool>,
}

/// `transfer.start` 的即时 result（终态响应另带 RunSummary）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferStartResult {
    pub task_id: String,
}

/// `verify.start` 参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyStartParams {
    /// 清单文件路径（.sha256 / .sfv / .txt）。
    pub manifest: String,
    /// 校验基目录（清单内相对路径的根）。
    pub base: String,
    /// 哈希算法标签（sha256/xxh3/crc32/md5，默认从清单推断为 sha256）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algo: Option<String>,
}

/// `verify.start` 的即时 result（终态响应另带逐项结果）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyStartResult {
    pub task_id: String,
}

/// `task.progress` 通知参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgressParams {
    pub task_id: String,
    pub done: u64,
    pub total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
}

/// `task.cancel` 参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCancelParams {
    pub task_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip_with_id() {
        let req = RpcRequest::new(RequestId::Number(0), method::PLUGIN_INFO);
        let line = to_line(&req).unwrap();
        assert!(!line.contains('\n'));
        let parsed = parse_request_line(&line).unwrap();
        assert_eq!(parsed, req);
        assert!(!parsed.is_notification());
    }

    #[test]
    fn notification_has_no_id() {
        let note = RpcRequest::notification(method::TASK_PROGRESS).with_params(TaskProgressParams {
            task_id: "t-42".into(),
            done: 1,
            total: 10,
            msg: Some("开始".into()),
        }).unwrap();
        let line = to_line(&note).unwrap();
        let parsed = parse_request_line(&line).unwrap();
        assert!(parsed.is_notification());
    }

    #[test]
    fn response_success_and_error() {
        let ok = RpcResponse::success(RequestId::Number(1), ScanStartResult { task_id: "t-1".into() }).unwrap();
        let parsed = parse_response_line(&to_line(&ok).unwrap()).unwrap();
        assert!(parsed.is_ok());
        assert_eq!(parsed.id, Some(RequestId::Number(1)));

        let err = RpcResponse::error(Some(RequestId::Number(2)), RpcError::new(codes::CANCELLED, "已取消"));
        let parsed = parse_response_line(&to_line(&err).unwrap()).unwrap();
        assert!(!parsed.is_ok());
        assert_eq!(parsed.error.unwrap().code, codes::CANCELLED);
    }

    #[test]
    fn parse_errors_map_to_codes() {
        assert_eq!(parse_request_line("{").unwrap_err().code, codes::PARSE_ERROR);
        assert_eq!(
            parse_request_line(r#"{"jsonrpc":"1.0","id":1,"method":"x"}"#).unwrap_err().code,
            codes::INVALID_REQUEST
        );
        assert_eq!(
            parse_request_line(r#"{"jsonrpc":"2.0","id":1,"method":"  "}"#).unwrap_err().code,
            codes::INVALID_REQUEST
        );
        assert_eq!(
            parse_request_line(r#"{"jsonrpc":"2.0","result":1,"error":{"code":1,"message":"x"}}"#)
                .unwrap_err()
                .code,
            codes::INVALID_REQUEST
        );
    }

    #[test]
    fn notification_line_is_not_a_response() {
        let note = r#"{"jsonrpc":"2.0","method":"task.progress","params":{"taskId":"t"}}"#;
        let err = parse_response_line(note).unwrap_err();
        assert_eq!(err.code, codes::INVALID_REQUEST);
        // 但可以按请求/通知解析
        assert!(parse_request_line(note).unwrap().is_notification());
    }

    #[test]
    fn error_codes_are_distinct() {
        let all = [
            codes::PARSE_ERROR,
            codes::INVALID_REQUEST,
            codes::METHOD_NOT_FOUND,
            codes::INVALID_PARAMS,
            codes::CANCELLED,
            codes::TIMEOUT,
            codes::PERMISSION_DENIED,
            codes::TASK_NOT_FOUND,
            codes::PLUGIN_INTERNAL,
        ];
        let unique: std::collections::HashSet<_> = all.iter().collect();
        assert_eq!(unique.len(), all.len());
    }

    #[test]
    fn plugin_info_camel_case_wire_format() {
        let info = PluginInfo {
            id: "vine.pulse".into(),
            version: "0.1.0".into(),
            api_version: "1.0".into(),
            capabilities: vec!["scan".into(), "report".into()],
        };
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value["apiVersion"], "1.0");
        assert_eq!(value["capabilities"].as_array().unwrap().len(), 2);
    }
}
