// SPDX-License-Identifier: GPL-2.0
/*
 * mship_modem_edge: talk to a modem that the bring-up kernel already started.
 *
 * Stage 1 boots the modem under QHEE but never registers its GLINK edge, so the modem's
 * messages are still unread in SMEM. This registers that edge, and nothing else: no
 * remoteproc, no SCM call, no reset line, no clock. The remoteproc node stays disabled.
 */
#include <linux/err.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/rpmsg/qcom_glink.h>

static char *path = "/soc@0/remoteproc@4080000/glink-edge";
module_param(path, charp, 0444);

static struct platform_device *pdev;
static struct device_node *node;
static struct qcom_glink_smem *edge;

static int __init mship_modem_edge_init(void)
{
	int ret;

	node = of_find_node_by_path(path);
	if (!node)
		return -ENODEV;
	pdev = platform_device_register_simple("mship-modem-edge", PLATFORM_DEVID_NONE, NULL, 0);
	if (IS_ERR(pdev)) {
		ret = PTR_ERR(pdev);
		goto put_node;
	}
	edge = qcom_glink_smem_register(&pdev->dev, node);
	if (IS_ERR(edge)) {
		ret = PTR_ERR(edge);
		dev_err(&pdev->dev, "GLINK edge failed: %d\n", ret);
		platform_device_unregister(pdev);
		goto put_node;
	}
	dev_info(&pdev->dev, "GLINK edge registered: %s\n", path);
	return 0;
put_node:
	of_node_put(node);
	return ret;
}
module_init(mship_modem_edge_init);

/* no exit: re-registering would rewind the FIFO indexes under a live modem */
MODULE_DESCRIPTION("GLINK edge for an already running modem");
MODULE_LICENSE("GPL");
