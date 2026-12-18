/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/
 */

/**
 * This tests that an update for an older version is only accepted when the
 * enterprise console marks it as a downgrade and it has the major version of
 * the application.
 */

setupTestCommon();
start_httpserver();
setUpdateURL(gURLData + gHTTPHandlerPath);
setUpdateChannel("test_channel");

const APP_VERSION = Services.appinfo.version;
const MAJOR_VERSION = parseInt(APP_VERSION, 10);
const OLDER_VERSION = `${MAJOR_VERSION}.0a0`;
const OLDER_MAJOR_VERSION = `${MAJOR_VERSION - 1}.0`;
const DOWNGRADE = 'downgrade="true"';

async function checkForUpdate(updateProps) {
  gResponseBody = getRemoteUpdatesXMLString(
    getRemoteUpdateString(updateProps, getRemotePatchString({}))
  );
  let checkResult = await waitForUpdateCheck(true, { updateCount: 1 });
  return checkResult.updates;
}

async function initWithPendingUpdate(updateProps) {
  writeStatusFile(STATE_PENDING);
  writeVersionFile(updateProps.appVersion);
  writeFile(getUpdateDirFile(FILE_UPDATE_MAR), "");
  const patches = getLocalPatchString({ state: STATE_PENDING });
  const updates = getLocalUpdateString(updateProps, patches);
  writeUpdatesToXMLFile(getLocalUpdatesXMLString(updates), true);

  await reloadUpdateManagerData();
  await reInitUpdateService();

  return gUpdateManager.getReadyUpdate();
}

add_task(async function testSelectUpdate() {
  Assert.less(
    Services.vc.compare(OLDER_VERSION, APP_VERSION),
    0,
    "The test needs a version older than the application's."
  );

  let updates = await checkForUpdate({ appVersion: OLDER_VERSION });
  Assert.equal(
    await gAUS.selectUpdate(updates),
    null,
    "An older version is discarded when it isn't marked as a downgrade."
  );

  updates = await checkForUpdate({
    appVersion: OLDER_MAJOR_VERSION,
    custom1: DOWNGRADE,
  });
  Assert.equal(
    await gAUS.selectUpdate(updates),
    null,
    "A downgrade to an older major version is discarded."
  );

  updates = await checkForUpdate({
    appVersion: OLDER_VERSION,
    custom1: DOWNGRADE,
    custom2: `previousAppVersion="${MAJOR_VERSION}.1"`,
  });
  Assert.equal(
    await gAUS.selectUpdate(updates),
    null,
    "A downgrade offered to another application version is discarded."
  );

  updates = await checkForUpdate({
    appVersion: OLDER_VERSION,
    custom1: DOWNGRADE,
  });
  Assert.equal(
    (await gAUS.selectUpdate(updates)).appVersion,
    OLDER_VERSION,
    "A downgrade within the major version is chosen."
  );
});

add_task(async function testDownloadDowngrade() {
  let updates = await checkForUpdate({
    appVersion: OLDER_VERSION,
    custom1: DOWNGRADE,
  });
  await waitForUpdateDownload(updates, Cr.NS_OK);
  await TestUtils.waitForCondition(() => readStatusFile() == STATE_PENDING);

  Assert.equal(
    readFile(getUpdateDirFile(FILE_UPDATE_VERSION)),
    OLDER_VERSION + "\n",
    "The version file holds the version of the downgrade."
  );
  Assert.equal(
    readFile(getUpdateDirFile(FILE_UPDATE_DOWNGRADE)),
    APP_VERSION + "\n",
    "The downgrade file holds the version of the application."
  );

  await TestUtils.waitForCondition(() =>
    readFile(getUpdateDirFile(FILE_ACTIVE_UPDATE_XML))?.includes(DOWNGRADE)
  );
  await reloadUpdateManagerData();
  await reInitUpdateService();

  let readyUpdate = await gUpdateManager.getReadyUpdate();
  Assert.equal(
    readyUpdate?.appVersion,
    OLDER_VERSION,
    "The pending downgrade is kept when the application starts."
  );
  Assert.equal(readStatusFile(), STATE_PENDING, "The downgrade is pending.");
  Assert.ok(
    getUpdateDirFile(FILE_UPDATE_DOWNGRADE).exists(),
    "The downgrade file is kept with the pending downgrade."
  );
});

add_task(async function testInitDiscardsPendingOlderVersions() {
  let readyUpdate = await initWithPendingUpdate({ appVersion: OLDER_VERSION });
  Assert.ok(
    !readyUpdate,
    "A pending older version is discarded when it isn't marked as a downgrade."
  );
  Assert.ok(
    !getUpdateDirFile(FILE_UPDATE_DOWNGRADE).exists(),
    "The downgrade file is removed with the discarded update."
  );

  readyUpdate = await initWithPendingUpdate({
    appVersion: OLDER_MAJOR_VERSION,
    custom1: DOWNGRADE,
  });
  Assert.ok(
    !readyUpdate,
    "A pending downgrade to an older major version is discarded."
  );

  readyUpdate = await initWithPendingUpdate({
    appVersion: OLDER_VERSION,
    custom1: DOWNGRADE,
    previousAppVersion: `${MAJOR_VERSION}.1`,
  });
  Assert.ok(
    !readyUpdate,
    "A pending downgrade of another application version is discarded."
  );
});

add_task(async function finish() {
  stop_httpserver(doTestFinish);
});
