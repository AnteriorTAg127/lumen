# 插件信任轮换：active / retired

插件市场用 ed25519 给 `index.json` 签名，客户端拿设置里的公钥列表做信任判定。
旧模型只有一个扁平列表 `plugins.trustedKeys`：列表非空就强制验签。换钥匙时只有两种
做法——立刻删旧钥匙（旧包全装不上），或者留着旧钥匙（新包全装不上）。缺一个过渡期。

本文定义「当前密钥 / 已退役密钥」两段式信任，让旧包在新钥匙生效后还能装、但明确打标，
直到仓库用新钥匙重新签名索引。

## 三段语义

| 位置 | 谁能用 | 行为 |
| --- | --- | --- |
| `active`（当前密钥，`plugins.trustedKeys`） | 新包 | 签名必须通过；不通过直接拒绝 |
| `retired`（已退役密钥，`plugins.retiredKeys`） | 旧包 | 验签通过后**放行但打标**：「旧密钥签名，请尽快用新密钥重签」 |
| 不在任一列表 | 任何包 | 拒绝（`active` 非空时） |

- `active` 里的钥匙优先。同一把钥匙同时出现在两个列表时按 `active` 处理，保存设置时
  也会把 retired 里的重复项剔掉，避免「到底是哪一档」的歧义。
- `retired` 不参与「是否强制验签」的判断。判断仍只看 `active` 是否为空。
- retired 命中只影响**信任判定**，不影响密码学验签：签名仍然必须能被这把钥匙验过。
  一把形状合法但签名对不上的钥匙，放在哪一档都不会让包通过。

## 向后兼容

`PluginSettings` 只做加法：

```rust
pub struct PluginSettings {
    pub trusted_keys: Vec<String>,   // 原样保留
    #[serde(default)]
    pub retired_keys: Vec<String>,   // 新增，缺省为空
}
```

- 老 `settings.json` 读进来没有 `retiredKeys`，`#[serde(default)]` 补空列表，行为与升级前
  完全一致。
- `trustedKeys` 仍然是一个 `Vec<String>`，前端输入框、CLI 参数、已有脚本都不用动。
- **`active` 为空时不强制验签的既有语义不变**：空列表的仓库、未签名的索引、随便一把
  陌生钥匙签的包，在 `trustedKeys=[]` 时都照旧可以装。此时 `trust` 报 `unverified`
  （已签名但没人管）或 `unsigned`（根本没签名），仅作展示，不拦安装。
- 两段列表都为空时，`retired` 也不产生任何强制力。

## 为什么不改成 struct 数组

看起来更干净的做法是把信任列表升级成对象数组：

```json
"trustedKeys": [{ "key": "…", "state": "active" }]
```

不这么做，原因有三条：

1. **破坏已有配置文件**。`settings.json` 里现存的 `trustedKeys: ["…"]` 会被反序列化
   拒绝或静默丢空，升级即失防（空列表 = 不强制验签），这是安全语义上的倒退。
2. **破坏前端输入**。`TrustedKeysPanel` 是一个「一行一把钥匙」的 textarea，值是字符串
   列表；改成对象要同时改读取、解析、保存、错误提示和用户已经贴过的内容。
3. **局部字段最容易解释、最容易回滚**。新增一个 `retiredKeys` 只影响「接受集合」，
   出问题时删掉这个字段就回到旧行为，不需要数据迁移，也不需要对旧版本做兼容分支。

一句话：这是信任策略的**增量**，不是数据模型的重新设计。字段少一个、语义多一档，
比一个更通用但需要迁移的结构更划算。

## 验签结果三态

`crates/lumen-plugins/src/registry.rs` 导出：

```rust
pub enum Trust {
    Active,                     // 命中当前密钥
    Retired { key: String },    // 命中退役密钥（归一化后的完整公钥）
    Untrusted,                  // 两边都没有，或签名验不过
}

pub fn trust_of(index: &RegistryIndex, active: &[String], retired: &[String]) -> Trust;
```

判定顺序：先用 `verify_signature()` 拿到索引声明的 keyId，再依次在 `active`、`retired`
里找 keyId 相同的钥匙，找到后必须用 `verify_with_key()` 真正验过才算命中；`active`
优先。任何一步失败都落到 `Untrusted`。

`SignatureVerdict` 在这三态之上再补两个展示档：

| `trust` 字段 | 含义 | 是否允许安装 |
| --- | --- | --- |
| `active` | 当前密钥签名且验过 | 是 |
| `retired` | 退役密钥签名且验过，带 `signatureWarning` | 是（打标） |
| `untrusted` | 强制验签但钥匙不在列表 / 验签失败 | 否（400） |
| `unverified` | 已签名，但 `active` 为空、未强制校验 | 是 |
| `unsigned` | 索引没有签名 | 是（`active` 为空时） |

`verify_entry_trusted` 是 `verify_entry` 的信任层重载：先看 `allows_install()`，再走原有
的 id / 版本 / `minLumen` / sha256 校验。既有 `verify_entry` 调用点不需要改。

## API 形状

市场索引的每个条目新增：

```json
{
  "signed": true,
  "trust": "retired",
  "trustKeyPrefix": "1a2b3c4d"
}
```

- `trust`：`active` / `retired` / `untrusted` / `unverified` / `unsigned`。
- `trustKeyPrefix`：命中时取命中公钥的前 8 个字符；`retired` 之外（`active` / `untrusted` / `unverified`）退化为索引 `keyId` 的前 8 位；未签名且没有 `keyId` 时为 `null`。

安装接口的响应在原有 `PluginInfo` 上新增：

```json
{ "signatureWarning": "旧密钥签名：keyId 1a2b3c4d…（建议用新密钥重签后重新索引）" }
```

`active` 或未强制校验时为 `null`。`untrusted` 仍然返回 400，文案不变：
「插件仓库签名校验失败：…」。

## 设置页

`TrustedKeysPanel`（设置页与 `/plugins` 页共用同一份组件）改成两栏：

- **当前密钥**：可增删，保存后用于新包验签；为空即不强制验签。
- **已退役密钥**：可增删，只用于放过旧包；命中时市场条目显示灰色「旧密钥」胶囊，
  安装响应带 `signatureWarning`。

两栏一次 PATCH 同时提交 `trustedKeys` 与 `retiredKeys`。后端校验每把钥匙的十六进制
形状（64 位 hex），去重，并把同时出现在 `active` 的钥匙从 retired 中剔除。

市场条目的胶囊按 `trust` 上色：`active` 绿色「已签名」、`retired` 灰色「旧密钥」、
`untrusted` 红色「未信任」；`unsigned` 在插件页沿用「未签名」，`unverified` 不打扰用户。

## CLI

`lumen plugin verify` 增加可重复的 `--retired <KEY_FILE>`：

```bash
lumen plugin verify repo/index.json --pub new.pub
lumen plugin verify repo/index.json --retired old.pub
lumen plugin verify repo/index.json --pub new.pub --retired old.pub
```

先试 `--pub`（按 active 处理，打印「签名有效」）；不匹配再逐个试 `--retired`，命中时
打印「旧密钥签名」并建议重签；都不匹配则报错退出。`keygen` 与 `index --sign` 不变。

## 轮换步骤

1. **生成新密钥**：`lumen plugin keygen --out keys/2026`，得到 `signing.key` / `signing.pub`。
2. **加入当前密钥**：设置页「当前密钥」追加新公钥，或直接改 `settings.json` 的
   `trustedKeys`；此时新旧两把都在 active，两边签名的包都能装。
3. **旧密钥移到退役**：把旧公钥从 `trustedKeys` 挪到 `retiredKeys`。旧包仍可安装，
   但会带 `signatureWarning` / 灰色「旧密钥」胶囊。
4. **重新索引并重签**：`lumen plugin index --repo . --sign keys/2026/signing.key`，发布
   `index.json`；新包全部走新钥匙，`active` 命中，无警告。
5. **清理退役列表**：确认没有用户还在装旧包后，从 `retiredKeys` 删除旧公钥。删除后
   旧包回到「拒绝」语义，轮换结束。

## 边界

- 没有在线撤销列表：retired 只是本地信任策略，撤销仍靠删钥匙 + 重新索引。
- SHA-256 内容校验与签名是两层：retired 只放松信任层，不放松内容层。
- retired 不延长任何有效期概念；它只是「还给旧包一次安装机会」的临时档位。

再钉一遍最容易被读反的那条：退役钥匙命中的包**能装**。`signature_verdict` 给
`trust="retired"`、`allows_install()` 为真，市场与安装响应里多一个 `signatureWarning`
（`SignatureVerdict::warning`），界面显示灰色「旧密钥」胶囊——所以「旧签名已失效」是误读，
失效发生在你从 `retiredKeys` 删掉那把公钥之后。

强制与否只看当前密钥：`enforced = !normalize_trust_keys(active).is_empty()`。当前列表为空时
retired 里的钥匙**不参与**任何判定（连「旧密钥」档都不会出现），`Trust::Untrusted` 也只有在
`enforced` 时才是红色拒绝；`trust_slug()` 的 `unsigned` / `unverified` / `untrusted` 三个词
是给界面用的，别拿它们当权限位。
