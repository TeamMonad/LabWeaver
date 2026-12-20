# 三节点路由实验命令模板：把 CLIENT 换成工作区里 client 的资源编号。
# 前提：已登记个人 SSH 公钥；教学账户只提供受限 route 操作。
lw vm ssh CLIENT -- -l lw-student route show
lw vm ssh CLIENT -- -l lw-student route add 192.168.50.0/24 via 192.168.40.2
lw vm ssh CLIENT -- -l lw-student route show
# 需要重做时：
# lw vm ssh CLIENT -- -l lw-student route clear
